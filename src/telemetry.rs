use std::ffi::c_void;
use std::io;
use std::ptr;
use std::slice;
use std::sync::OnceLock;

use crate::client::NativeBuild;
use crate::{PROT_READ, PROT_WRITE, getpagesize, mprotect};

const REQUEST_URL: usize = 0xb0;

#[repr(C)]
struct RequestUrl {
    capacity: usize,
    data: *const u8,
    len: usize,
}

// The host returns its boxed future as a data pointer and vtable in RAX:RDX.
#[repr(C)]
struct SendFuture {
    data: *mut c_void,
    vtable: *const c_void,
}

type SendRequest = unsafe extern "C-unwind" fn(*const c_void, *mut c_void) -> SendFuture;

static ORIGINAL_SEND: OnceLock<SendRequest> = OnceLock::new();

pub(crate) fn hook_address() -> usize {
    send_request as *const () as usize
}

pub(crate) fn install(base: usize, build: NativeBuild) -> io::Result<()> {
    let (send_slot, send_request_target) = match build {
        NativeBuild::V101321 => (0x187fee18, 0x16dd7835),
        NativeBuild::V101652 => (0x19ca6030, 0x18160541),
        NativeBuild::Unknown => return Err(io::Error::other("unverified Phoenix transport")),
    };
    let address = base + send_slot;
    let slot = ptr::with_exposed_provenance_mut::<SendRequest>(address);
    let page_size = unsafe { getpagesize() } as usize;
    let page = ptr::with_exposed_provenance_mut(address / page_size * page_size);

    // The checked build has a single resolved slot for this transport method.
    // The preload constructor runs before Phoenix starts its network workers.
    unsafe {
        if slot.cast::<usize>().read() != base + send_request_target {
            return Err(io::Error::other("unexpected Phoenix HTTP transport target"));
        }
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = slot.read();
        ORIGINAL_SEND.get_or_init(|| original);
        slot.write(send_request);
        if mprotect(page, page_size, PROT_READ) != 0 {
            let error = io::Error::last_os_error();
            slot.write(original);
            mprotect(page, page_size, PROT_READ);
            return Err(error);
        }
    }
    Ok(())
}

unsafe extern "C-unwind" fn send_request(
    transport: *const c_void,
    request: *mut c_void,
) -> SendFuture {
    // The transport owns this request and its Rust String. A zero length
    // makes Phoenix reject the URL before sending while preserving the
    // allocation for its normal cleanup.
    let url = unsafe { &mut *request.byte_add(REQUEST_URL).cast::<RequestUrl>() };
    if url.len != 0 && url.len <= url.capacity {
        let bytes = unsafe { slice::from_raw_parts(url.data, url.len) };
        if str::from_utf8(bytes).is_ok_and(is_telemetry_url) {
            url.len = 0;
        }
    }
    let original = ORIGINAL_SEND.get().expect("installed HTTP transport");
    unsafe { original(transport, request) }
}

fn is_telemetry_url(url: &str) -> bool {
    let Some((host, path)) = url
        .strip_prefix("https://")
        .and_then(|url| url.split_once('/'))
        .and_then(|(host, path)| Some((host, path.strip_prefix("api/")?)))
    else {
        return false;
    };
    let host = host.strip_suffix(":443").unwrap_or(host);
    if !["discord.com", "discordapp.com"].iter().any(|domain| {
        host == *domain
            || host.strip_suffix(domain).is_some_and(|prefix| {
                prefix.ends_with('.')
                    && prefix
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
            })
    }) {
        return false;
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let route = match path.split_once('/') {
        Some((version, rest))
            if version.strip_prefix('v').is_some_and(|version| {
                !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
            }) =>
        {
            rest
        }
        _ => path,
    };
    matches!(route.trim_end_matches('/'), "science" | "metrics/v2")
}

#[cfg(test)]
mod tests {
    use super::is_telemetry_url;

    #[test]
    fn matches_discord_telemetry_routes_only() {
        for url in [
            "https://discord.com/api/v9/science?test=true",
            "https://discord.com/api/v10/metrics/v2",
            "https://discord.com/api/science",
            "https://canary.discord.com/api/v99/metrics/v2/",
            "https://discordapp.com:443/api/v10/science",
        ] {
            assert!(is_telemetry_url(url), "{url}");
        }
        for url in [
            "https://discord.com/api/v9/channels/123/messages",
            "https://discord.com/api/v9/metrics/v20",
            "https://discord.com/api/v10/science-fiction",
            "https://discord.com/api/v10/gateway?path=/api/v10/science",
            "https://discord.com/api/v/science",
            "https://discord.com.example.org/api/v10/science",
            "https://example.org/abc.discord.com/api/v10/science",
        ] {
            assert!(!is_telemetry_url(url), "{url}");
        }
    }
}
