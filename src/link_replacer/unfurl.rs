//! Ask Discord for the embed it would create for a replacement URL. This
//! capability is fixed to the unfurler route; session headers never leave the
//! process except in this HTTPS request to Discord.
use std::ffi::c_void;
use std::io::Write;
use std::process::{Command, Stdio};
use std::slice;
use std::sync::Mutex;
use std::time::Instant;

use serde_json::{Value, json};

#[repr(C)]
struct HostBytes {
    table: *const c_void,
    data: *const u8,
    len: usize,
    owner: usize,
}

#[repr(C)]
struct HeaderEntry {
    tag: usize,
    links: [usize; 2],
    value: HostBytes,
    sensitive: usize,
    name: HostBytes,
    hash: usize,
}

#[repr(C)]
struct HeaderMapPrefix {
    state: [usize; 3],
    capacity: usize,
    entries: *const HeaderEntry,
    len: usize,
}

struct Session {
    host: String,
    version: String,
    authorization: String,
    super_properties: Option<String>,
}

#[derive(Default)]
struct KnownSession {
    session: Option<Session>,
    ambiguous: bool,
}
static SESSION: Mutex<KnownSession> = Mutex::new(KnownSession {
    session: None,
    ambiguous: false,
});

fn api_base(url: &str) -> Option<(&str, &str)> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once("/api/")?;
    if !matches!(
        host,
        "discord.com" | "canary.discord.com" | "ptb.discord.com" | "discordapp.com"
    ) {
        return None;
    }
    let version = path.split('/').next()?;
    if !version.starts_with('v')
        || version.len() < 2
        || !version[1..].bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some((host, version))
}

unsafe fn bytes(value: &HostBytes) -> Option<&[u8]> {
    if value.data.is_null() || value.len > 4096 {
        return None;
    }
    Some(unsafe { slice::from_raw_parts(value.data, value.len) })
}

fn header_value(value: &[u8]) -> Option<String> {
    let text = str::from_utf8(value).ok()?;
    if text.is_empty()
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_graphic() || byte == b' ')
        || text.contains(['"', '\\'])
    {
        return None;
    }
    Some(text.to_owned())
}

/// Called only with a checked Phoenix HTTP request before its normal send.
/// Read the allowlisted headers; never retain the request or transport.
pub(super) unsafe fn observe(request: *const u8, url: &str) {
    let Some((host, version)) = api_base(url) else {
        return;
    };
    let map = unsafe { &*request.cast::<HeaderMapPrefix>() };
    if map.entries.is_null() || map.len == 0 || map.len > 256 {
        return;
    }
    let mut authorization = None;
    let mut super_properties = None;
    for entry in unsafe { slice::from_raw_parts(map.entries, map.len) } {
        if entry.tag & 0xff == 2 {
            continue;
        }
        let name = if entry.name.table.is_null() {
            (entry.name.data.addr() == 16).then_some("authorization")
        } else {
            unsafe { bytes(&entry.name) }.and_then(|name| str::from_utf8(name).ok())
        };
        let Some(name) = name else {
            continue;
        };
        if name.eq_ignore_ascii_case("authorization") {
            authorization = unsafe { bytes(&entry.value) }.and_then(header_value);
        } else if name.eq_ignore_ascii_case("x-super-properties") {
            super_properties = unsafe { bytes(&entry.value) }.and_then(header_value);
        }
    }
    let Some(authorization) = authorization else {
        return;
    };
    if let Ok(mut known) = SESSION.lock() {
        if known.ambiguous {
            return;
        }
        if known
            .session
            .as_ref()
            .is_some_and(|old| old.authorization != authorization)
        {
            known.session = None;
            known.ambiguous = true;
            return;
        }
        known.session = Some(Session {
            host: host.into(),
            version: version.into(),
            authorization,
            super_properties,
        });
    }
}

fn quote_config(value: &str) -> String {
    let mut quoted = String::from("\"");
    for character in value.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

pub(super) fn available() -> bool {
    SESSION
        .lock()
        .is_ok_and(|known| !known.ambiguous && known.session.is_some())
}

pub(super) fn fetch(url: &str, deadline: Instant) -> Option<Vec<Value>> {
    if url.len() > 2048 || !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    let known = SESSION.lock().ok()?;
    if known.ambiguous {
        return None;
    }
    let session = known.session.as_ref()?;
    let endpoint = format!(
        "https://{}/api/{}/unfurler/embed-urls",
        session.host, session.version
    );
    let payload = json!({"urls":[url]}).to_string();
    let mut config = format!(
        "header = {}\ndata-binary = {}\n",
        quote_config(&format!("Authorization: {}", session.authorization)),
        quote_config(&payload)
    );
    if let Some(properties) = &session.super_properties {
        config.push_str(&format!(
            "header = {}\n",
            quote_config(&format!("X-Super-Properties: {properties}"))
        ));
    }
    drop(known);
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let timeout = format!("{:.3}", remaining.as_secs_f64().clamp(0.001, 8.0));
    let mut child = Command::new("/usr/bin/curl")
        .env_clear()
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--max-time",
            &timeout,
            "--connect-timeout",
            "2",
            "--max-filesize",
            "524288",
            "--proto",
            "=https",
            "--noproxy",
            "*",
            "--request",
            "POST",
            "--header",
            "Content-Type: application/json",
            "--config",
            "-",
            "--url",
            &endpoint,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    child.stdin.take()?.write_all(config.as_bytes()).ok()?;
    // Erase the temporary configuration after handing it to curl.
    unsafe { config.as_mut_vec().fill(0) };
    let output = child.wait_with_output().ok()?;
    if !output.status.success() || output.stdout.len() > 512 * 1024 {
        return None;
    }
    let response: Value = serde_json::from_slice(&output.stdout).ok()?;
    let embeds = response.get("embeds")?.as_array()?;
    let mut result = Vec::new();
    for mut embed in embeds
        .iter()
        .filter(|embed| embed.is_object())
        .take(10)
        .cloned()
    {
        embed["url"] = url.into();
        result.push(embed);
    }
    (!result.is_empty()).then_some(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_discord_api_origins_are_sessions() {
        assert_eq!(
            api_base("https://discord.com/api/v9/channels/1"),
            Some(("discord.com", "v9"))
        );
        assert!(api_base("https://discord.com.evil.org/api/v9/channels/1").is_none());
        assert!(api_base("http://discord.com/api/v9/channels/1").is_none());
        assert!(api_base("https://discord.com/api/vx/channels/1").is_none());
    }

    #[test]
    fn curl_config_escapes_json_and_rejects_header_injection() {
        assert_eq!(
            quote_config("{\"urls\":[\"https://example.org\"]}"),
            "\"{\\\"urls\\\":[\\\"https://example.org\\\"]}\""
        );
        assert!(header_value(b"token\r\nheader: evil").is_none());
        assert!(header_value(b"token\"evil").is_none());
    }

    #[test]
    fn observes_standard_authorization_without_retaining_host_memory() {
        let value = b"fixture-session";
        let entry = HeaderEntry {
            tag: 0,
            links: [0; 2],
            value: HostBytes {
                table: std::ptr::null(),
                data: value.as_ptr(),
                len: value.len(),
                owner: 0,
            },
            sensitive: 0,
            name: HostBytes {
                table: std::ptr::null(),
                data: std::ptr::without_provenance(16),
                len: 0,
                owner: 0,
            },
            hash: 0,
        };
        let map = HeaderMapPrefix {
            state: [0; 3],
            capacity: 1,
            entries: &entry,
            len: 1,
        };
        unsafe {
            observe(
                (&raw const map).cast::<u8>(),
                "https://discord.com/api/v9/channels/1/messages",
            );
        }
        let known = SESSION.lock().unwrap();
        let session = known.session.as_ref().unwrap();
        assert_eq!(session.authorization, "fixture-session");
        assert_eq!(session.host, "discord.com");
    }
}
