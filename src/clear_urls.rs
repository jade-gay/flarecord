//! ClearURLs provider rules for outgoing channel messages. Native request
//! ownership stays in LinkReplacer's checked transport adapter.

use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use regex::{Regex, RegexBuilder};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use url::Url;

use crate::preferences::{PluginPreferences, Preferences};

pub(crate) const ID: &str = "builtin/clear-urls";
pub(crate) const NAME: &str = "ClearURLs";
pub(crate) const DESCRIPTION: &str =
    "Remove tracking elements from URLs in messages you send or edit.";
const RULES_URL: &str = "https://raw.githubusercontent.com/ClearURLs/Rules/master/data.min.json";
// ClearURLs Rules, LGPL-3.0: https://github.com/ClearURLs/Rules
const BUNDLED_RULES: &[u8] = include_bytes!("clear_urls/rules.json");

static ENABLED: AtomicBool = AtomicBool::new(false);
static FETCHING: AtomicBool = AtomicBool::new(false);
static RULES: RwLock<Option<Arc<Vec<RuleSet>>>> = RwLock::new(None);
static URL_PATTERN: OnceLock<Regex> = OnceLock::new();

#[derive(Deserialize)]
struct Data {
    providers: Providers,
}

// Provider order matters when a raw rule changes a URL before another
// provider checks it. Vencord follows the order in the rule document.
struct Providers(Vec<Provider>);

impl<'de> Deserialize<'de> for Providers {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OrderedProviders;
        impl<'de> Visitor<'de> for OrderedProviders {
            type Value = Providers;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a ClearURLs provider map")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut providers = Vec::with_capacity(map.size_hint().unwrap_or(0));
                while let Some((_, provider)) = map.next_entry::<String, Provider>()? {
                    providers.push(provider);
                }
                Ok(Providers(providers))
            }
        }
        deserializer.deserialize_map(OrderedProviders)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Provider {
    url_pattern: String,
    #[serde(default)]
    rules: Vec<String>,
    #[serde(default)]
    raw_rules: Vec<String>,
    #[serde(default)]
    exceptions: Vec<String>,
}

struct RuleSet {
    url: Regex,
    parameters: Vec<Regex>,
    raw: Vec<Regex>,
    exceptions: Vec<Regex>,
}

fn pattern(source: &str) -> io::Result<Regex> {
    RegexBuilder::new(source)
        .case_insensitive(true)
        .build()
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

fn compile(data: &[u8]) -> io::Result<Vec<RuleSet>> {
    let data: Data = serde_json::from_slice(data)?;
    let mut result = Vec::with_capacity(data.providers.0.len());
    for provider in data.providers.0 {
        let compiled: io::Result<RuleSet> = (|| {
            Ok(RuleSet {
                url: pattern(&provider.url_pattern)?,
                parameters: provider
                    .rules
                    .iter()
                    .map(|rule| pattern(rule))
                    .collect::<io::Result<_>>()?,
                raw: provider
                    .raw_rules
                    .iter()
                    .map(|rule| pattern(rule))
                    .collect::<io::Result<_>>()?,
                exceptions: provider
                    .exceptions
                    .iter()
                    .map(|rule| pattern(rule))
                    .collect::<io::Result<_>>()?,
            })
        })();
        // A JavaScript-only expression should not discard the other providers.
        if let Ok(rule) = compiled {
            result.push(rule);
        }
    }
    if result.is_empty() {
        return Err(io::Error::other("ClearURLs supplied no usable providers"));
    }
    Ok(result)
}

pub(crate) fn initialize(saved: Option<&PluginPreferences>) {
    let enabled = saved.is_some_and(|plugin| plugin.enabled);
    ENABLED.store(enabled, Ordering::Release);
    if enabled {
        load_bundled();
        fetch_rules();
    }
}

pub(crate) fn update(edit: impl FnOnce(&mut PluginPreferences)) -> io::Result<()> {
    if !crate::link_replacer::installed() {
        return Err(io::Error::other("ClearURLs could not initialize."));
    }
    let enabled = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(plugin.enabled)
    })?;
    ENABLED.store(enabled, Ordering::Release);
    if enabled {
        load_bundled();
        fetch_rules();
    }
    Ok(())
}

fn load_bundled() {
    if RULES.read().is_ok_and(|rules| rules.is_some()) {
        return;
    }
    match compile(BUNDLED_RULES) {
        Ok(rules) => {
            if let Ok(mut current) = RULES.write() {
                *current = Some(Arc::new(rules));
            }
        }
        Err(error) => eprintln!("Flarecord: ClearURLs bundled rules: {error}"),
    }
}

fn fetch_rules() {
    if FETCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let launched = std::thread::Builder::new()
        .name("flarecord-clear-urls".into())
        .spawn(|| {
            let result = Command::new("curl")
                .args([
                    "--disable",
                    "--fail",
                    "--location",
                    "--silent",
                    "--show-error",
                    "--proto",
                    "=https",
                    "--proto-redir",
                    "=https",
                    "--max-time",
                    "15",
                    "--max-filesize",
                    "2097152",
                    RULES_URL,
                ])
                .output()
                .and_then(|output| {
                    if !output.status.success() || output.stdout.len() > 2 * 1024 * 1024 {
                        Err(io::Error::other("rule download failed"))
                    } else {
                        compile(&output.stdout)
                    }
                });
            match result {
                Ok(rules) => {
                    if let Ok(mut current) = RULES.write() {
                        *current = Some(Arc::new(rules));
                    }
                }
                Err(error) => {
                    if RULES.read().is_ok_and(|rules| rules.is_none()) {
                        eprintln!("Flarecord: ClearURLs: {error}");
                    }
                }
            }
            FETCHING.store(false, Ordering::Release);
        });
    if let Err(error) = launched {
        FETCHING.store(false, Ordering::Release);
        eprintln!("Flarecord: ClearURLs: {error}");
    }
}

fn clean_url(input: &str, rules: &[RuleSet]) -> Option<String> {
    let mut url = Url::parse(input).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.query_pairs().next().is_none() {
        return None;
    }
    let mut changed = false;
    for provider in rules {
        let current = url.as_str();
        if !provider.url.is_match(current)
            || provider
                .exceptions
                .iter()
                .any(|exception| exception.is_match(current))
        {
            continue;
        }
        if !provider.parameters.is_empty() {
            let mut removed = false;
            let kept: Vec<(String, String)> = url
                .query_pairs()
                .filter_map(|(key, value)| {
                    if provider.parameters.iter().any(|rule| rule.is_match(&key)) {
                        removed = true;
                        None
                    } else {
                        Some((key.into_owned(), value.into_owned()))
                    }
                })
                .collect();
            if removed {
                url.query_pairs_mut().clear().extend_pairs(kept);
                if url.query() == Some("") {
                    url.set_query(None);
                }
                changed = true;
            }
        }
        for raw in &provider.raw {
            let current = url.as_str();
            let replacement = raw.replace(current, "");
            if replacement != current
                && let Ok(parsed) = Url::parse(&replacement)
            {
                url = parsed;
                changed = true;
            }
        }
    }
    changed.then(|| url.into())
}

fn clean_content(content: &str, rules: &[RuleSet]) -> Option<String> {
    let detector = URL_PATTERN
        .get_or_init(|| Regex::new(r#"(?i)https?://[^\s<>"'`]+"#).expect("fixed URL detector"));
    let mut result = String::with_capacity(content.len());
    let mut copied = 0;
    let mut changed = false;
    for found in detector.find_iter(content) {
        let raw = found.as_str();
        let trimmed = raw.trim_end_matches(['.', ',', ':', ';', '!', '?', ')', ']']);
        if let Some(cleaned) = clean_url(trimmed, rules) {
            result.push_str(&content[copied..found.start()]);
            result.push_str(&cleaned);
            result.push_str(&raw[trimmed.len()..]);
            copied = found.end();
            changed = true;
        }
    }
    if !changed {
        return None;
    }
    result.push_str(&content[copied..]);
    Some(result)
}

pub(crate) fn outgoing(body: &[u8]) -> Option<Vec<u8>> {
    if !ENABLED.load(Ordering::Acquire) {
        return None;
    }
    let rules = RULES.read().ok()?.as_ref()?.clone();
    let mut message: Value = serde_json::from_slice(body).ok()?;
    let content = message.as_object_mut()?.get_mut("content")?;
    let replacement = clean_content(content.as_str()?, &rules)?;
    *content = Value::String(replacement);
    serde_json::to_vec(&message).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_matching_parameters_and_raw_paths_without_touching_metadata() {
        let rules = compile(br#"{"providers":{"global":{"urlPattern":".*","rules":["utm_[a-z]+","fbclid"]},"shop":{"urlPattern":"^https://shop\\.example/","rawRules":["/ref=[^/?]*"],"exceptions":["/checkout"]}}}"#).unwrap();
        let source =
            "See https://shop.example/item/ref=feed?sku=42&utm_source=x&fbclid=abc#details.";
        assert_eq!(
            clean_content(source, &rules).unwrap(),
            "See https://shop.example/item?sku=42#details."
        );
        assert_eq!(
            clean_content("https://shop.example/checkout?utm_source=x", &rules).unwrap(),
            "https://shop.example/checkout"
        );
        let body = serde_json::json!({"content":source,"nonce":"keep","attachments":[{"id":"1"}]});
        ENABLED.store(true, Ordering::Release);
        *RULES.write().unwrap() = Some(Arc::new(rules));
        let output: Value =
            serde_json::from_slice(&outgoing(&serde_json::to_vec(&body).unwrap()).unwrap())
                .unwrap();
        assert_eq!(output["nonce"], "keep");
        assert_eq!(output["attachments"], body["attachments"]);
        assert_eq!(
            output["content"],
            "See https://shop.example/item?sku=42#details."
        );
    }

    #[test]
    fn bundled_rules_cover_amazon_and_global_tracking() {
        let rules = compile(BUNDLED_RULES).unwrap();
        let source: Data = serde_json::from_slice(BUNDLED_RULES).unwrap();
        assert_eq!(rules.len(), source.providers.0.len());
        let link =
            "https://www.amazon.com/dp/product/ref=abc?sku=1&pd_rd_i=x&utm_source=newsletter";
        assert_eq!(
            clean_url(link, &rules).unwrap(),
            "https://www.amazon.com/dp/product?sku=1"
        );
        assert_eq!(
            clean_url("https://example.com/?a=1&fbclid=abc", &rules).unwrap(),
            "https://example.com/?a=1"
        );
        let content = clean_content(
            "https://x.com/user/status/123?utm_source=share&s=20",
            &rules,
        )
        .unwrap();
        let message = serde_json::json!({"content":content,"nonce":"keep"});
        let output = crate::link_replacer::Site::parse(crate::link_replacer::DEFAULT_SITE)
            .unwrap()
            .outgoing(&serde_json::to_vec(&message).unwrap())
            .unwrap();
        let output: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(output["content"], "https://fxtwitter.com/user/status/123");
        assert_eq!(output["nonce"], "keep");
    }
}
