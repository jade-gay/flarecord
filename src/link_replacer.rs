//! LinkReplacer host interface v1. Native adapters supply message text; this
//! module owns URL matching and never receives Phoenix pointers.

use std::io;
use std::sync::RwLock;

use serde_json::Value;

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};

mod embeds;
mod native;
mod receive;
mod unfurl;

pub(crate) const ID: &str = "builtin/link-replacer";
pub(crate) const NAME: &str = "LinkReplacer";
pub(crate) const DESCRIPTION: &str =
    "Replace X links with your custom site when sending and receiving messages.";

pub(crate) const DEFAULT_SITE: &str = "fxtwitter.com";
static SITE: RwLock<Option<Site>> = RwLock::new(None);

pub(crate) fn installed() -> bool {
    native::installed()
}

pub(crate) fn site(saved: Option<&PluginPreferences>) -> io::Result<Site> {
    Site::parse(
        saved
            .and_then(|plugin| plugin.replacement_site.as_deref())
            .unwrap_or(DEFAULT_SITE),
    )
}

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    saved: Option<&PluginPreferences>,
) -> io::Result<()> {
    let selected = saved
        .filter(|plugin| plugin.enabled)
        .map(|plugin| site(Some(plugin)))
        .transpose()?;
    native::install(base, build)?;
    *SITE
        .write()
        .map_err(|_| io::Error::other("LinkReplacer state unavailable"))? = selected;
    Ok(())
}

pub(crate) fn update(edit: impl FnOnce(&mut PluginPreferences)) -> io::Result<()> {
    if !installed() {
        return Err(io::Error::other("LinkReplacer could not initialize."));
    }
    let selected = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        let selected = site(Some(plugin))?;
        plugin.replacement_site = Some(selected.as_str().into());
        Ok(plugin.enabled.then_some(selected))
    })?;
    *SITE
        .write()
        .map_err(|_| io::Error::other("LinkReplacer state unavailable"))? = selected;
    Ok(())
}

fn outgoing(body: &[u8]) -> Option<Vec<u8>> {
    SITE.read().ok()?.as_ref()?.outgoing(body)
}

fn outgoing_with_clear_urls(body: &[u8]) -> Option<Vec<u8>> {
    let cleaned = crate::clear_urls::outgoing(body);
    let source = cleaned.as_deref().unwrap_or(body);
    outgoing(source).or(cleaned)
}

fn incoming(body: &[u8]) -> Option<Vec<u8>> {
    receive::replace(body)
}

fn message_route(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let Some((host, path)) = rest.split_once('/') else {
        return false;
    };
    if !matches!(
        host,
        "discord.com"
            | "discord.com:443"
            | "canary.discord.com"
            | "ptb.discord.com"
            | "discordapp.com"
    ) {
        return false;
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let Some(mut path) = path.strip_prefix("api/") else {
        return false;
    };
    if let Some((version, rest)) = path.split_once('/')
        && version.strip_prefix('v').is_some_and(|version| {
            !version.is_empty() && version.bytes().all(|byte| byte.is_ascii_digit())
        })
    {
        path = rest;
    }
    let mut segments = path.trim_end_matches('/').split('/');
    segments.next() == Some("channels")
        && segments.next().is_some_and(numeric_id)
        && segments.next() == Some("messages")
        && match segments.next() {
            None => true,
            Some(id) => numeric_id(id) && segments.next().is_none(),
        }
}

fn numeric_id(id: &str) -> bool {
    !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Site(String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Link {
    pub original: String,
    pub replacement: String,
    pub embed: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Replacement {
    pub content: String,
    pub links: Vec<Link>,
}

impl Site {
    pub fn parse(input: &str) -> io::Result<Self> {
        let input = input.trim();
        let scheme = if starts(input.as_bytes(), b"https://") {
            8
        } else if starts(input.as_bytes(), b"http://") {
            7
        } else {
            0
        };
        let site = input[scheme..]
            .strip_suffix('/')
            .unwrap_or(&input[scheme..]);
        if site.len() > 253
            || !site.contains('.')
            || site.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            })
        {
            return Err(io::Error::other(
                "Enter a site such as fxtwitter.com, without a path, port, or query.",
            ));
        }
        Ok(Self(site.to_ascii_lowercase()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn replace(&self, text: &str) -> Option<Replacement> {
        let mut result = Replacement {
            content: String::new(),
            links: Vec::new(),
        };
        let mut copied = 0;
        let mut at = 0;
        let bytes = text.as_bytes();
        while at < bytes.len() {
            if bytes[at] == b'`' {
                let run = bytes[at..].iter().take_while(|&&byte| byte == b'`').count();
                let marker = &text[at..at + run];
                at += run;
                let mut closed = false;
                while let Some(end) = text[at..].find(marker) {
                    let end = at + end;
                    let length = bytes[end..]
                        .iter()
                        .take_while(|&&byte| byte == b'`')
                        .count();
                    at = end + length;
                    if length == run {
                        closed = true;
                        break;
                    }
                }
                // An unmatched code delimiter leaves the remaining text alone.
                if !closed {
                    at = bytes.len();
                }
                continue;
            }
            let scheme = if starts(&bytes[at..], b"https://") {
                8
            } else if starts(&bytes[at..], b"http://") {
                7
            } else if starts(&bytes[at..], b"www.x.com") || starts(&bytes[at..], b"x.com") {
                0
            } else {
                at += 1;
                continue;
            };
            if text[..at].chars().next_back().is_some_and(|character| {
                !(character.is_whitespace() || character.is_ascii() && boundary(character as u8))
            }) {
                at += 1;
                continue;
            }
            let host_start = at + scheme;
            let end = text[host_start..]
                .char_indices()
                .find_map(|(offset, character)| {
                    (character.is_whitespace()
                        || matches!(character, '<' | '>' | '`' | '"' | '\'' | '[' | ']'))
                    .then_some(host_start + offset)
                })
                .unwrap_or(bytes.len());
            let authority_end = bytes[host_start..end]
                .iter()
                .position(|&byte| matches!(byte, b'/' | b'?' | b'#' | b')' | b',' | b';' | b'!'))
                .map_or(end, |offset| host_start + offset);
            let authority_end = trim_url_end(text, host_start, authority_end);
            let authority = &text[host_start..authority_end];
            let (host_end, valid_authority) = match authority.split_once(':') {
                Some((host, port)) => (
                    host_start + host.len(),
                    !port.is_empty()
                        && port.bytes().all(|byte| byte.is_ascii_digit())
                        && port.parse::<u16>().is_ok(),
                ),
                None => (authority_end, true),
            };
            let host = &bytes[host_start..host_end];
            if valid_authority
                && !authority.contains('@')
                && (host.eq_ignore_ascii_case(b"x.com") || host.eq_ignore_ascii_case(b"www.x.com"))
                && !host.eq_ignore_ascii_case(self.0.as_bytes())
            {
                result.content.push_str(&text[copied..host_start]);
                result.content.push_str(self.as_str());
                copied = host_end;
                let url_end = trim_url_end(text, at, end);
                let mut replacement = text[at..host_start].to_owned();
                replacement.push_str(self.as_str());
                replacement.push_str(&text[host_end..url_end]);
                result.links.push(Link {
                    original: text[at..url_end].into(),
                    replacement,
                    embed: at == 0 || bytes[at - 1] != b'<',
                });
            }
            at = end.max(at + 1);
        }
        if result.links.is_empty() {
            return None;
        }
        result.content.push_str(&text[copied..]);
        Some(result)
    }

    /// Change only the top-level content field, preserving reply references,
    /// attachment metadata, allowed mentions, and every other request field.
    pub fn outgoing(&self, body: &[u8]) -> Option<Vec<u8>> {
        let mut message: Value = serde_json::from_slice(body).ok()?;
        let content = message.as_object_mut()?.get_mut("content")?;
        let replacement = self.replace(content.as_str()?)?;
        *content = Value::String(replacement.content);
        serde_json::to_vec(&message).ok()
    }

    #[cfg(test)]
    fn incoming_with(
        &self,
        body: &[u8],
        mut fetch: impl FnMut(&str) -> Option<Value>,
    ) -> Option<Vec<u8>> {
        self.incoming_with_known(body, &[], &mut fetch)
    }

    fn incoming_with_known(
        &self,
        body: &[u8],
        known: &[Link],
        mut fetch: impl FnMut(&str) -> Option<Value>,
    ) -> Option<Vec<u8>> {
        let mut message: Value = serde_json::from_slice(body).ok()?;
        if !message.get("id")?.is_string() || !message.get("channel_id")?.is_string() {
            return None;
        }
        let mut links = known.to_vec();
        let mut changed = false;
        if let Some(content) = message
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
            && let Some(replacement) = self.replace(&content)
        {
            message["content"] = replacement.content.into();
            links = replacement.links;
            changed = true;
        }
        let mut retained = Vec::new();
        let mut originals = Vec::new();
        if let Some(existing) = message.get("embeds") {
            for embed in existing.as_array()? {
                if let Some(replacement) = embed
                    .get("url")
                    .and_then(Value::as_str)
                    .and_then(|url| self.replace(url))
                {
                    changed = true;
                    for link in replacement.links {
                        if !links
                            .iter()
                            .any(|known| known.replacement == link.replacement)
                        {
                            links.push(link);
                        }
                    }
                }
                if let Some(link) = links
                    .iter()
                    .find(|link| original_embed_for(embed, link, self))
                {
                    changed = true;
                    originals.push((link.replacement.clone(), embed.clone()));
                } else {
                    retained.push(embed.clone());
                }
            }
        }
        if !changed {
            return None;
        }
        let suppressed = message
            .get("flags")
            .and_then(Value::as_u64)
            .is_some_and(|flags| flags & 4 != 0);
        if !suppressed {
            for link in links.iter().filter(|link| link.embed).take(10) {
                let url = if link.replacement.starts_with("http://")
                    || link.replacement.starts_with("https://")
                {
                    link.replacement.clone()
                } else if starts(link.replacement.as_bytes(), b"http://")
                    || starts(link.replacement.as_bytes(), b"https://")
                {
                    let (scheme, rest) = link.replacement.split_once("://")?;
                    format!("{}://{rest}", scheme.to_ascii_lowercase())
                } else {
                    format!("https://{}", link.replacement)
                };
                if retained.len() >= 10 {
                    break;
                }
                let original = originals
                    .iter()
                    .filter(|(replacement, _)| replacement == &link.replacement)
                    .map(|(_, embed)| embed)
                    .max_by_key(|embed| embed_quality(embed));
                let mut already: Option<Value> = None;
                while let Some(index) = retained
                    .iter()
                    .position(|embed| replacement_embed_for(embed, &url, self))
                {
                    let embed = retained.remove(index);
                    if already
                        .as_ref()
                        .is_none_or(|previous| embed_quality(&embed) > embed_quality(previous))
                    {
                        already = Some(embed);
                    }
                }
                let metadata = fetch(&url);
                let exact = metadata
                    .as_ref()
                    .and_then(|metadata| metadata.get("_flarecord_unfurled"))
                    .and_then(Value::as_array);
                if let Some(exact) = exact {
                    retained.extend(exact.iter().take(10 - retained.len()).cloned());
                    continue;
                }
                let adapted = original
                    .map(|original| adapt_embed(original.clone(), &url, self, metadata.as_ref()));
                let selected = match (adapted, already) {
                    (Some(adapted), Some(already))
                        if embed_quality(&already) >= embed_quality(&adapted) =>
                    {
                        Some(already)
                    }
                    (Some(adapted), _) => Some(adapted),
                    (None, Some(already)) => Some(already),
                    (None, None) => metadata,
                };
                if let Some(embed) = selected {
                    retained.push(embed);
                }
            }
        }
        message["embeds"] = retained.into();
        serde_json::to_vec(&message).ok()
    }
}

fn starts(text: &[u8], prefix: &[u8]) -> bool {
    text.get(..prefix.len())
        .is_some_and(|text| text.eq_ignore_ascii_case(prefix))
}

fn original_embed_for(embed: &Value, link: &Link, site: &Site) -> bool {
    let Some(url) = embed.get("url").and_then(Value::as_str) else {
        return false;
    };
    let host = web_host(url).unwrap_or_default();
    let provider = embed
        .get("provider")
        .and_then(|provider| provider.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let x_embed = matches!(
        host,
        "x.com" | "www.x.com" | "twitter.com" | "www.twitter.com"
    ) || provider.eq_ignore_ascii_case("x")
        || provider.eq_ignore_ascii_case("twitter");
    if !x_embed {
        return false;
    }
    if url == link.original || url == link.replacement {
        return true;
    }
    let Some(post) = post_id(url, site) else {
        return false;
    };
    post_id(&link.original, site) == Some(post)
}

fn replacement_embed_for(embed: &Value, url: &str, site: &Site) -> bool {
    let Some(existing) = embed.get("url").and_then(Value::as_str) else {
        return false;
    };
    if existing == url {
        return true;
    }
    web_host(existing).is_some_and(|host| host.eq_ignore_ascii_case(site.as_str()))
        && post_id(existing, site).is_some()
        && post_id(existing, site) == post_id(url, site)
}

fn web_host(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    rest.split(['/', '?', '#']).next()
}

fn post_id<'a>(url: &'a str, site: &Site) -> Option<&'a str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    let (host, path) = rest.split_once('/')?;
    if !matches!(
        host,
        "x.com" | "www.x.com" | "twitter.com" | "www.twitter.com"
    ) && !host.eq_ignore_ascii_case(site.as_str())
    {
        return None;
    }
    let mut segments = path.split('/');
    segments.next()?;
    if !segments.next()?.eq_ignore_ascii_case("status") {
        return None;
    }
    let id = segments.next()?.split(['?', '#']).next()?;
    numeric_id(id).then_some(id)
}

fn embed_quality(embed: &Value) -> usize {
    usize::from(embed.get("image").is_some()) * 4
        + usize::from(embed.get("video").is_some()) * 4
        + usize::from(embed.get("thumbnail").is_some()) * 2
        + usize::from(embed.get("author").is_some())
}

fn adapt_embed(mut original: Value, url: &str, site: &Site, metadata: Option<&Value>) -> Value {
    original["url"] = url.into();
    original["provider"] = metadata
        .and_then(|metadata| metadata.get("provider"))
        .cloned()
        .unwrap_or_else(|| serde_json::json!({"name":site.as_str()}));
    if let Some(metadata) = metadata {
        for key in ["image", "video", "thumbnail"] {
            if original.get(key).is_none()
                && let Some(media) = metadata.get(key)
            {
                original[key] = media.clone();
            }
        }
        for key in ["title", "description"] {
            if original.get(key).is_none()
                && let Some(value) = metadata.get(key)
            {
                original[key] = value.clone();
            }
        }
        if metadata.get("video").is_some() {
            original["type"] = "video".into();
        }
    }
    original
}

fn boundary(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b'<' | b'(' | b'[' | b']' | b'"' | b'\'' | b'|' | b'*' | b'~'
        )
}

fn trim_url_end(text: &str, start: usize, mut end: usize) -> usize {
    let bytes = text.as_bytes();
    while end > start && matches!(bytes[end - 1], b'.' | b',' | b';' | b'!' | b':') {
        end -= 1;
    }
    while end > start && bytes[end - 1] == b')' {
        let url = &bytes[start..end];
        if url.iter().filter(|&&byte| byte == b'(').count()
            >= url.iter().filter(|&&byte| byte == b')').count()
        {
            break;
        }
        end -= 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_channel_message_routes_are_eligible() {
        for url in [
            "https://discord.com/api/v9/channels/123/messages",
            "https://discord.com/api/v10/channels/123/messages/456",
            "https://canary.discord.com/api/channels/123/messages?wait=true",
        ] {
            assert!(message_route(url), "{url}");
        }
        for url in [
            "https://discord.com.evil.org/api/v9/channels/123/messages",
            "https://discord.com/api/v9/channels/123/messages/search",
            "https://discord.com/api/v9/channels/123/messages/456/reactions",
            "https://discord.com/api/v9/channels/abc/messages",
            "https://discord.com/api/v9/webhooks/123/token",
            "https://discord.com/api/v9/users/@me",
        ] {
            assert!(!message_route(url), "{url}");
        }
    }

    #[test]
    fn accepts_a_custom_site_or_pasted_origin() {
        for input in [
            "hellokitty123.com",
            " https://HELLOKITTY123.com/ ",
            "http://hellokitty123.com",
            "HTTPS://hellokitty123.com/",
        ] {
            assert_eq!(Site::parse(input).unwrap().as_str(), "hellokitty123.com");
        }
        for input in [
            "",
            "https://",
            "site",
            "a..com",
            "-a.com",
            "a-.com",
            "a.com/path",
            "a.com?x",
            "a.com#x",
            "user@a.com",
            "a.com:443",
            "a.com\\path",
            "a.com\nother.com",
            "a.com//",
        ] {
            assert!(Site::parse(input).is_err(), "{input}");
        }
    }

    #[test]
    fn replaces_sites_preserving_the_entire_rest_of_each_link() {
        let site = Site::parse("hellokitty123.com").unwrap();
        let result = site
            .replace("🌸 https://x.com/person/status/123?s=20#video and HTTP://WWW.X.COM/other")
            .unwrap();
        assert_eq!(
            result.content,
            "🌸 https://hellokitty123.com/person/status/123?s=20#video and HTTP://hellokitty123.com/other"
        );
        assert_eq!(result.links.len(), 2);
        assert_eq!(
            result.links[0].replacement,
            "https://hellokitty123.com/person/status/123?s=20#video"
        );
    }

    #[test]
    fn leaves_other_sites_emails_and_nested_urls_alone() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        for text in [
            "https://notx.com/a",
            "https://x.com.example.org/a",
            "https://example.org/x.com/a",
            "https://example.org/?next=https://x.com/a",
            "https://x.com@example.org/a",
            "https://x.com:443@example.org/a",
            "https://x.com:invalid/a",
            "https://x.com:65536/a",
            "me@x.com",
            "ax.com/a",
            "https://fxtwitter.com/a",
        ] {
            assert!(site.replace(text).is_none(), "{text}");
        }
    }

    #[test]
    fn preserves_markdown_code_and_suppressed_embeds() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        let result = site.replace("`https://x.com/code` <https://x.com/quiet> [post](https://x.com/a).\n```rust\nhttps://x.com/code\n```").unwrap();
        assert_eq!(
            result.content,
            "`https://x.com/code` <https://fxtwitter.com/quiet> [post](https://fxtwitter.com/a).\n```rust\nhttps://x.com/code\n```"
        );
        assert!(!result.links[0].embed);
        assert!(result.links[1].embed);
        assert_eq!(result.links[1].replacement, "https://fxtwitter.com/a");
    }

    #[test]
    fn handles_bare_links_and_does_not_cascade_replacements() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        assert_eq!(
            site.replace("x.com/a www.x.com/b").unwrap().content,
            "fxtwitter.com/a fxtwitter.com/b"
        );
        assert!(site.replace("hello there").is_none());
        assert!(
            Site::parse("x.com")
                .unwrap()
                .replace("https://x.com/a")
                .is_none()
        );
    }

    #[test]
    fn preserves_request_metadata_when_replacing_outgoing_content() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        let original = serde_json::json!({
            "content": "https://x.com/person/status/1",
            "allowed_mentions": { "parse": [], "replied_user": false },
            "message_reference": { "message_id": "42" },
            "attachments": [{ "id": "0", "description": "https://x.com/alt" }],
            "nonce": "1234", "flags": 4
        });
        let mut expected = original.clone();
        expected["content"] = "https://fxtwitter.com/person/status/1".into();
        let result: Value = serde_json::from_slice(
            &site
                .outgoing(&serde_json::to_vec(&original).unwrap())
                .unwrap(),
        )
        .unwrap();
        assert_eq!(result, expected);
        for body in [
            b"bad json".as_slice(),
            b"[]",
            b"{}",
            b"{\"content\":null}",
            b"{\"content\":\"unchanged\"}",
        ] {
            assert!(site.outgoing(body).is_none());
        }
    }

    #[test]
    fn preserves_unclosed_code_and_trailing_punctuation() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        assert!(site.replace("`unclosed https://x.com/a").is_none());
        assert!(site.replace("``https://x.com/a` x.com/b").is_none());
        assert_eq!(
            site.replace("See https://x.com. And x.com!")
                .unwrap()
                .content,
            "See https://fxtwitter.com. And fxtwitter.com!"
        );
    }

    #[test]
    fn recognizes_unicode_whitespace_and_preserves_ports() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        let result = site
            .replace("https://x.com/a\u{a0}https://x.com:8443/b\u{2003}終わり")
            .unwrap();
        assert_eq!(
            result.content,
            "https://fxtwitter.com/a\u{a0}https://fxtwitter.com:8443/b\u{2003}終わり"
        );
        assert_eq!(result.links.len(), 2);
    }

    #[test]
    fn incoming_replaces_content_and_embed_metadata_locally() {
        let site = Site::parse("hellokitty123.com").unwrap();
        let original = serde_json::json!({
            "id":"123", "channel_id":"456", "author":{"id":"789"},
            "content":"https://x.com/person/status/1", "attachments":[{"id":"9"}],
            "embeds":[{"url":"https://x.com/person/status/1","title":"Original X embed"},{"url":"https://example.org/other","title":"Other site"}]
        });
        let mut fetched = Vec::new();
        let body = site
            .incoming_with(&serde_json::to_vec(&original).unwrap(), |url| {
                fetched.push(url.to_owned());
                Some(serde_json::json!({"url":url,"title":"Replacement embed","type":"link"}))
            })
            .unwrap();
        let result: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(fetched, ["https://hellokitty123.com/person/status/1"]);
        assert_eq!(
            result["content"],
            "https://hellokitty123.com/person/status/1"
        );
        assert_eq!(result["embeds"][0], original["embeds"][1]);
        assert_eq!(result["embeds"][1]["title"], "Original X embed");
        assert_eq!(result["embeds"][1]["provider"]["name"], "hellokitty123.com");
        assert_eq!(result["author"], original["author"]);
        assert_eq!(result["attachments"], original["attachments"]);
        assert_eq!(original["content"], "https://x.com/person/status/1");
    }

    #[test]
    fn partial_embed_updates_work_without_rewriting_unrelated_data() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        let original = serde_json::json!({"id":"123","channel_id":"456","embeds":[{"url":"https://x.com/post","title":"X"}]});
        let result = site
            .incoming_with(&serde_json::to_vec(&original).unwrap(), |url| {
                Some(serde_json::json!({"url":url,"title":"Mirror"}))
            })
            .unwrap();
        let result: Value = serde_json::from_slice(&result).unwrap();
        assert!(result.get("content").is_none());
        assert_eq!(result["embeds"][0]["url"], "https://fxtwitter.com/post");
    }

    #[test]
    fn keeps_full_post_media_and_emits_one_replacement_card() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        let content = "https://x.com/Roselle_Vi/status/2133640005494923371";
        let links = site.replace(content).unwrap().links;
        let message = serde_json::json!({
            "id":"123", "channel_id":"456", "content":content,
            "embeds":[{
                "type":"rich", "url":"https://twitter.com/Roselle_Vi/status/2133640005494923371",
                "provider":{"name":"X","icon_url":"https://example.org/x.png"},
                "author":{"name":"Roselle Vi"}, "description":"Commission Samira x oc ❤️",
                "image":{"url":"https://example.org/full-post.jpg","width":800,"height":1000}
            },{
                "type":"article", "url":"https://fxtwitter.com/Roselle_Vi/status/2133640005494923371",
                "provider":{"name":"FxTwitter"}, "title":"Caption only"
            }]
        });
        let result = site
            .incoming_with(&serde_json::to_vec(&message).unwrap(), |url| {
                Some(serde_json::json!({"url":url,"type":"article","title":"Roselle Vi","provider":{"name":"FxTwitter"}}))
            })
            .unwrap();
        let result: Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(result["embeds"].as_array().unwrap().len(), 1);
        assert_eq!(result["embeds"][0]["provider"]["name"], "FxTwitter");
        assert_eq!(
            result["embeds"][0]["image"]["url"],
            "https://example.org/full-post.jpg"
        );
        assert_eq!(
            result["embeds"][0]["description"],
            "Commission Samira x oc ❤️"
        );
        let update = serde_json::json!({"id":"123","channel_id":"456","embeds":message["embeds"]});
        let updated = site
            .incoming_with_known(&serde_json::to_vec(&update).unwrap(), &links, |_| None)
            .unwrap();
        let updated: Value = serde_json::from_slice(&updated).unwrap();
        assert_eq!(updated["embeds"].as_array().unwrap().len(), 1);
        assert_eq!(
            updated["embeds"][0]["image"]["url"],
            "https://example.org/full-post.jpg"
        );
    }

    #[test]
    fn uses_discord_unfurled_embed_without_merging_x_fields() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        let message = serde_json::json!({
            "id":"123", "channel_id":"456",
            "content":"https://x.com/person/status/123",
            "embeds":[{"url":"https://twitter.com/person/status/123","provider":{"name":"X"},"title":"Old X card"}]
        });
        let exact = serde_json::json!({
            "url":"https://fxtwitter.com/person/status/123", "type":"rich",
            "author":{"name":"Person","icon_url":"https://example.org/avatar.jpg"},
            "description":"The full caption", "fields":[{"name":"Stats","value":"❤️ 10K"}],
            "video":{"url":"https://example.org/video.mp4"}
        });
        let second = serde_json::json!({
            "url":"https://fxtwitter.com/person/status/123", "type":"image",
            "image":{"url":"https://example.org/second.jpg"}
        });
        let result = site
            .incoming_with(&serde_json::to_vec(&message).unwrap(), |_| {
                Some(serde_json::json!({"_flarecord_unfurled":[exact.clone(),second.clone()]}))
            })
            .unwrap();
        let result: Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(result["embeds"].as_array().unwrap().len(), 2);
        assert_eq!(result["embeds"][0]["description"], "The full caption");
        assert_eq!(
            result["embeds"][0]["author"]["icon_url"],
            "https://example.org/avatar.jpg"
        );
        assert_eq!(result["embeds"][0]["fields"][0]["value"], "❤️ 10K");
        assert_eq!(
            result["embeds"][1]["image"]["url"],
            "https://example.org/second.jpg"
        );
        assert!(result["embeds"][0].get("_flarecord_unfurled").is_none());
        let known = site
            .replace("https://x.com/person/status/123")
            .unwrap()
            .links;
        let repeated = serde_json::json!({
            "id":"123", "channel_id":"456",
            "content":"https://x.com/person/status/123",
            "embeds":result["embeds"]
        });
        let again = site
            .incoming_with_known(&serde_json::to_vec(&repeated).unwrap(), &known, |_| {
                Some(serde_json::json!({"_flarecord_unfurled":[exact.clone(),second.clone()]}))
            })
            .unwrap();
        let again: Value = serde_json::from_slice(&again).unwrap();
        assert_eq!(again["embeds"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn suppressed_links_do_not_fetch_and_failed_fetches_keep_available_media() {
        let site = Site::parse(DEFAULT_SITE).unwrap();
        for (content, flags) in [("<https://x.com/post>", 0), ("https://x.com/post", 4)] {
            let message = serde_json::json!({"id":"1","channel_id":"2","content":content,"flags":flags,"embeds":[]});
            assert!(
                site.incoming_with(&serde_json::to_vec(&message).unwrap(), |_| panic!(
                    "suppressed embed fetched"
                ))
                .is_some()
            );
        }
        let message = serde_json::json!({"id":"1","channel_id":"2","content":"https://x.com/post","embeds":[{"url":"https://x.com/post","title":"X"}]});
        let result = site
            .incoming_with(&serde_json::to_vec(&message).unwrap(), |_| None)
            .unwrap();
        let result: Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(result["content"], "https://fxtwitter.com/post");
        assert_eq!(result["embeds"].as_array().unwrap().len(), 1);
        assert_eq!(result["embeds"][0]["url"], "https://fxtwitter.com/post");
    }

    #[test]
    fn saved_site_defaults_and_invalid_sites_are_explicit() {
        assert_eq!(site(None).unwrap().as_str(), DEFAULT_SITE);
        let saved: PluginPreferences =
            serde_json::from_str(r#"{"replacement_site":"hellokitty123.com","enabled":false}"#)
                .unwrap();
        assert_eq!(site(Some(&saved)).unwrap().as_str(), "hellokitty123.com");
        assert!(!saved.enabled);
        assert!(native::install(0, NativeBuild::Unknown).is_err());
    }
}
