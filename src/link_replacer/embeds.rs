//! Fetch public Open Graph metadata without Discord credentials.
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::unfurl;

const MAX_HTML: usize = 512 * 1024;
const MAX_CACHE: usize = 128;
struct Cached {
    url: String,
    expires: Instant,
    embed: Option<Value>,
    exact: bool,
}
static CACHE: Mutex<Vec<Cached>> = Mutex::new(Vec::new());

pub(super) fn cached(url: &str) -> Option<Option<Value>> {
    CACHE
        .lock()
        .ok()?
        .iter()
        .find(|cached| {
            cached.url == url
                && cached.expires > Instant::now()
                && (cached.exact || !unfurl::available())
        })
        .map(|cached| cached.embed.clone())
}

pub(super) fn fetch(url: &str, deadline: Instant) -> Option<Value> {
    if let Some(cached) = cached(url) {
        return cached;
    }
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return None;
    }
    let embed = unfurl::fetch(url, deadline)
        .map(|embed| json!({"_flarecord_unfurled":embed}))
        .or_else(|| {
            fx_status_id(url)
                .and_then(|id| {
                    let api = format!("https://api.fxtwitter.com/2/status/{id}");
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    download(&api, remaining).and_then(|body| fx_metadata(url, &body))
                })
                .or_else(|| {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    (!remaining.is_zero())
                        .then(|| download(url, remaining).and_then(|html| metadata(url, &html)))
                        .flatten()
                })
        });
    let lifetime = if embed.is_some() { 900 } else { 30 };
    let exact = embed
        .as_ref()
        .is_some_and(|embed| embed.get("_flarecord_unfurled").is_some());
    if let Ok(mut cache) = CACHE.lock() {
        cache.retain(|cached| cached.url != url && cached.expires > Instant::now());
        if cache.len() >= MAX_CACHE {
            cache.remove(0);
        }
        cache.push(Cached {
            url: url.into(),
            expires: Instant::now() + Duration::from_secs(lifetime),
            embed: embed.clone(),
            exact,
        });
    }
    embed
}

fn download(url: &str, timeout: Duration) -> Option<String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    let timeout = format!("{:.3}", timeout.as_secs_f64().clamp(0.001, 4.0));
    let output = Command::new("curl")
        .env_remove("LD_PRELOAD")
        .env_remove("FLARECORD_LAUNCH_PID")
        .args([
            "--disable",
            "--silent",
            "--fail",
            "--location",
            "--max-redirs",
            "3",
            "--connect-timeout",
            "2",
            "--max-time",
            &timeout,
            "--max-filesize",
            "524288",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--user-agent",
            "Discordbot/2.0",
            "--url",
            url,
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() || output.stdout.len() > MAX_HTML {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn fx_status_id(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    if !matches!(host, "fxtwitter.com" | "www.fxtwitter.com") {
        return None;
    }
    let mut segments = path.split('/');
    segments.next()?;
    if !segments.next()?.eq_ignore_ascii_case("status") {
        return None;
    }
    let id = segments.next()?.split(['?', '#']).next()?;
    (id.len() >= 2 && id.len() <= 20 && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(id)
}

fn fx_metadata(url: &str, body: &str) -> Option<Value> {
    let response: Value = serde_json::from_str(body).ok()?;
    if response.get("code")?.as_u64()? != 200 {
        return None;
    }
    let status = response.get("status")?;
    let text = status
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let author = status.get("author");
    let name = author
        .and_then(|author| author.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let handle = author
        .and_then(|author| author.get("screen_name"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let media = status.get("media");
    let photo = media
        .and_then(|media| media.get("photos"))
        .and_then(Value::as_array)
        .and_then(|photos| photos.first());
    let video = media
        .and_then(|media| media.get("videos"))
        .and_then(Value::as_array)
        .and_then(|videos| videos.first());
    if text.is_empty() && photo.is_none() && video.is_none() {
        return None;
    }
    let mut embed = json!({"type":if video.is_some(){"video"}else{"rich"},"url":url,
        "provider":{"name":"FxTwitter"}});
    if !name.is_empty() {
        let display = if handle.is_empty() {
            name.to_owned()
        } else {
            format!("{name} (@{handle})")
        };
        embed["author"] = json!({"name":limited(&display,256)});
        if let Some(avatar) = author
            .and_then(|author| author.get("avatar_url"))
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
        {
            embed["author"]["icon_url"] = avatar.into();
        }
    }
    if !text.is_empty() {
        embed["description"] = limited(text, 4096).into();
    }
    if let Some(photo) = photo
        && let Some(image) = photo
            .get("url")
            .and_then(Value::as_str)
            .and_then(|image| media_url(url, image))
    {
        embed["image"] = json!({"url":image});
        media_dimensions(&mut embed["image"], photo);
    }
    if let Some(video) = video {
        if let Some(source) = video
            .get("url")
            .and_then(Value::as_str)
            .and_then(|source| media_url(url, source))
        {
            embed["video"] = json!({"url":source});
            media_dimensions(&mut embed["video"], video);
        }
        if let Some(thumbnail) = video
            .get("thumbnail_url")
            .and_then(Value::as_str)
            .and_then(|thumbnail| media_url(url, thumbnail))
        {
            embed["thumbnail"] = json!({"url":thumbnail});
        }
    }
    if let Some(timestamp) = status.get("created_at").and_then(Value::as_str) {
        embed["timestamp"] = timestamp.into();
    }
    Some(embed)
}

fn media_dimensions(embed: &mut Value, media: &Value) {
    for dimension in ["width", "height"] {
        if let Some(value) = media
            .get(dimension)
            .and_then(Value::as_u64)
            .filter(|&value| value > 0 && value <= 16384)
        {
            embed[dimension] = value.into();
        }
    }
}

fn metadata(url: &str, html: &str) -> Option<Value> {
    let mut properties = BTreeMap::new();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        rest = &rest[at + 1..];
        if let Some(comment) = rest.strip_prefix("!--") {
            rest = comment.split_once("-->").map_or("", |(_, rest)| rest);
            continue;
        }
        let Some(end) = tag_end(rest) else {
            break;
        };
        let tag = &rest[..end];
        rest = &rest[end + 1..];
        let name_end = tag
            .find(|character: char| character.is_whitespace() || character == '/')
            .unwrap_or(tag.len());
        let name = &tag[..name_end];
        if name.eq_ignore_ascii_case("script") || name.eq_ignore_ascii_case("style") {
            let close = format!("</{}", name.to_ascii_lowercase());
            let lower = rest.to_ascii_lowercase();
            rest = lower.find(&close).map_or("", |at| &rest[at..]);
            continue;
        }
        if !name.eq_ignore_ascii_case("meta") {
            continue;
        }
        let attributes = attributes(&tag[name_end..]);
        let key = attributes
            .get("property")
            .or_else(|| attributes.get("name"));
        if let (Some(key), Some(value)) = (key, attributes.get("content")) {
            properties
                .entry(key.to_ascii_lowercase())
                .or_insert_with(|| value.clone());
        }
    }
    let title = properties
        .get("og:title")
        .or_else(|| properties.get("twitter:title"))
        .filter(|value| !value.trim().is_empty());
    let description = properties
        .get("og:description")
        .or_else(|| properties.get("twitter:description"))
        .or_else(|| properties.get("description"));
    let image = properties
        .get("og:image:secure_url")
        .or_else(|| properties.get("og:image"))
        .or_else(|| properties.get("twitter:image"))
        .and_then(|image| media_url(url, image));
    let video = properties
        .get("og:video:secure_url")
        .or_else(|| properties.get("og:video:url"))
        .or_else(|| properties.get("og:video"))
        .and_then(|video| media_url(url, video));
    if title.is_none() && image.is_none() && video.is_none() {
        return None;
    }
    let mut embed = json!({"type":if video.is_some(){"video"}else{"article"},"url":url});
    if let Some(title) = title {
        embed["title"] = limited(title, 256).into();
    }
    if let Some(description) = description {
        embed["description"] = limited(description, 4096).into();
    }
    if let Some(provider) = properties.get("og:site_name") {
        embed["provider"] = json!({"name":limited(provider,256)});
    }
    if let Some(image) = image {
        embed[if video.is_some() {
            "thumbnail"
        } else {
            "image"
        }] = json!({"url":image});
    }
    if let Some(video) = video {
        embed["video"] = json!({"url":video});
    }
    for (kind, source) in [
        ("thumbnail", "image"),
        ("image", "image"),
        ("video", "video"),
    ] {
        if embed.get(kind).is_none() {
            continue;
        }
        for dimension in ["width", "height"] {
            if let Some(number) = properties
                .get(&format!("og:{source}:{dimension}"))
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|&number| number > 0 && number <= 16384)
            {
                embed[kind][dimension] = number.into();
            }
        }
    }
    Some(embed)
}

fn media_url(page: &str, media: &str) -> Option<String> {
    let media = media.trim();
    if media.starts_with("https://") || media.starts_with("http://") {
        return Some(media.into());
    }
    let (scheme, rest) = page.split_once("://")?;
    if media.starts_with("//") {
        return Some(format!("{scheme}:{media}"));
    }
    if media.contains(':') || media.is_empty() {
        return None;
    }
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    if media.starts_with('/') {
        return Some(format!("{scheme}://{host}{media}"));
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
    let combined = if directory.is_empty() {
        media.to_owned()
    } else {
        format!("{directory}/{media}")
    };
    let mut parts = Vec::new();
    for part in combined.split('/') {
        match part {
            "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    Some(format!("{scheme}://{host}/{}", parts.join("/")))
}

fn limited(text: &str, length: usize) -> String {
    text.chars().take(length).collect()
}

fn tag_end(text: &str) -> Option<usize> {
    let mut quote = None;
    for (at, character) in text.char_indices() {
        if let Some(current) = quote {
            if character == current {
                quote = None;
            }
        } else if matches!(character, '\'' | '"') {
            quote = Some(character);
        } else if character == '>' {
            return Some(at);
        }
    }
    None
}

fn attributes(mut text: &str) -> BTreeMap<String, String> {
    let mut result = BTreeMap::new();
    loop {
        text = text
            .trim_start_matches(|character: char| character.is_whitespace() || character == '/');
        if text.is_empty() {
            break;
        }
        let end = text
            .find(|character: char| character.is_whitespace() || character == '=')
            .unwrap_or(text.len());
        let name = text[..end].to_ascii_lowercase();
        text = text[end..].trim_start();
        let Some(value) = text.strip_prefix('=') else {
            continue;
        };
        text = value.trim_start();
        let value = if let Some(quote) = text
            .chars()
            .next()
            .filter(|&character| matches!(character, '\'' | '"'))
        {
            text = &text[1..];
            let end = text.find(quote).unwrap_or(text.len());
            let value = &text[..end];
            text = text.get(end + 1..).unwrap_or("");
            value
        } else {
            let end = text.find(char::is_whitespace).unwrap_or(text.len());
            let value = &text[..end];
            text = &text[end..];
            value
        };
        result.entry(name).or_insert_with(|| unescape(value));
    }
    result
}

fn unescape(text: &str) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        result.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(end) = rest.find(';').filter(|&end| end <= 12) else {
            result.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let character = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            entity => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|number| u32::from_str_radix(number, 16).ok())
                .or_else(|| {
                    entity
                        .strip_prefix('#')
                        .and_then(|number| number.parse().ok())
                })
                .and_then(char::from_u32),
        };
        if let Some(character) = character {
            result.push(character);
        } else {
            result.push_str(&rest[..=end]);
        }
        rest = &rest[end + 1..];
    }
    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_custom_site_metadata_and_keeps_replacement_as_link() {
        let embed=metadata("https://hellokitty123.com/person/status/123",r#"<html><head><meta property="og:title" content="Hello &amp; &#x1f338;"><META CONTENT='a > b' PROPERTY='og:description'><meta property=og:url content=https://x.com/person/status/123><meta property="og:site_name" content="Custom site"><meta property="og:image" content="/images/post.jpg"><meta property="og:video" content="https://cdn.example.org/video.mp4"><meta property="og:video:width" content="1280"><meta property="og:video:height" content="720"></head>"#).unwrap();
        assert_eq!(embed["url"], "https://hellokitty123.com/person/status/123");
        assert_eq!(embed["title"], "Hello & 🌸");
        assert_eq!(embed["description"], "a > b");
        assert_eq!(
            embed["thumbnail"]["url"],
            "https://hellokitty123.com/images/post.jpg"
        );
        assert_eq!(embed["video"]["width"], 1280);
        assert_eq!(embed["type"], "video");
    }
    #[test]
    fn ignores_fake_tags_in_comments_and_scripts_and_non_web_media() {
        assert!(metadata("https://example.org/post",r#"<!-- <meta property="og:title" content="fake"> --><script>const s='<meta property="og:title" content="fake">';</script><meta property="og:image" content="file:///private">"#).is_none());
        assert_eq!(
            media_url("https://example.org/a/post", "../image.png").as_deref(),
            Some("https://example.org/image.png")
        );
        assert_eq!(
            media_url("https://example.org/post", "//cdn.example.org/image.png").as_deref(),
            Some("https://cdn.example.org/image.png")
        );
        assert!(media_url("https://example.org/post", "javascript:alert(1)").is_none());
    }
    #[test]
    fn handles_missing_malformed_and_empty_metadata() {
        for html in [
            "",
            "<meta property=og:title>",
            "<meta property='og:title' content=''",
            "<meta property='og:description' content='only description'>",
        ] {
            assert!(metadata("https://example.org/a", html).is_none());
        }
        assert_eq!(unescape("a &unknown; &amp; &#169;"), "a &unknown; & ©");
    }

    #[test]
    fn twitter_card_image_uses_a_large_image_embed() {
        let embed = metadata(
            "https://hellokitty123.com/person/status/123",
            r#"<meta name="twitter:title" content="A post"><meta name="twitter:image" content="/post.jpg">"#,
        )
        .unwrap();
        assert_eq!(embed["type"], "article");
        assert_eq!(embed["image"]["url"], "https://hellokitty123.com/post.jpg");
        assert!(embed.get("thumbnail").is_none());
    }
    #[test]
    fn fx_post_api_provides_full_photo_and_author() {
        let url = "https://fxtwitter.com/Roselle_Vi/status/2133640005494923371";
        assert_eq!(fx_status_id(url), Some("2133640005494923371"));
        let body = r#"{"code":200,"status":{"text":"Commission Samira x oc ❤️","created_at":"2026-12-18T00:00:00Z","author":{"name":"Roselle Vi","screen_name":"Roselle_Vi","avatar_url":"https://example.org/avatar.jpg"},"media":{"photos":[{"url":"https://example.org/full-post.jpg","width":800,"height":1000}],"videos":[]}}}"#;
        let embed = fx_metadata(url, body).unwrap();
        assert_eq!(embed["url"], url);
        assert_eq!(embed["author"]["name"], "Roselle Vi (@Roselle_Vi)");
        assert_eq!(embed["description"], "Commission Samira x oc ❤️");
        assert_eq!(embed["image"]["url"], "https://example.org/full-post.jpg");
        assert_eq!(embed["image"]["height"], 1000);
        assert!(fx_metadata(url, r#"{"code":404,"status":null}"#).is_none());
    }
}
