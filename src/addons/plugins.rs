use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use rquickjs::{Context, Function, Object, Runtime};
use serde::Deserialize;

use super::{Source, local_sources};
use crate::{
    call_timer, clear_urls, composer_buttons, disable_call_idle, link_replacer,
    message_click_actions, notification_volume, one_ping_per_dm, volume_multiplier,
};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Plugin {
    pub api_version: u32,
    pub name: String,
    pub description: String,
    pub author: Option<String>,
    #[serde(default)]
    pub settings: BTreeMap<String, Setting>,
    pub action: Option<Action>,
}

#[derive(Deserialize)]
pub(crate) struct Setting {
    pub label: String,
    pub default: bool,
}

#[derive(Deserialize)]
pub(crate) struct Action {
    pub label: String,
}

pub(crate) fn sources() -> io::Result<Vec<Source>> {
    local_sources("plugins", ".plugin.js")
}

pub(crate) fn inspect(source: &str) -> io::Result<Plugin> {
    let (manifest, _) = source_parts(source)?;
    let plugin: Plugin = serde_json::from_str(manifest)?;
    if plugin.api_version != 1 {
        return Err(io::Error::other("unsupported plugin API version"));
    }
    if plugin.name.is_empty()
        || plugin.name.len() > 100
        || plugin.description.len() > 300
        || plugin
            .author
            .as_ref()
            .is_some_and(|author| author.len() > 100)
        || plugin
            .action
            .as_ref()
            .is_none_or(|action| action.label.is_empty() || action.label.len() > 70)
        || plugin.settings.len() > 16
        || plugin.settings.iter().any(|(key, setting)| {
            key.is_empty()
                || key.len() > 80
                || setting.label.is_empty()
                || setting.label.len() > 100
        })
    {
        return Err(io::Error::other("invalid plugin metadata"));
    }
    Ok(plugin)
}

pub(crate) fn composer() -> Plugin {
    Plugin {
        api_version: 1,
        name: composer_buttons::NAME.into(),
        description: composer_buttons::DESCRIPTION.into(),
        author: None,
        settings: composer_buttons::BUTTONS
            .iter()
            .map(|button| {
                (
                    button.key.into(),
                    Setting {
                        label: button.label.into(),
                        default: true,
                    },
                )
            })
            .collect(),
        action: None,
    }
}

pub(crate) fn telemetry() -> Plugin {
    Plugin {
        api_version: 1,
        name: "Block Telemetry".into(),
        description: "Block Discord analytics, client metrics, and automatic crash reports. Restart Discord to apply changes.".into(),
        author: None,
        settings: BTreeMap::new(),
        action: None,
    }
}

pub(crate) fn link_replacer() -> Plugin {
    Plugin {
        api_version: 1,
        name: link_replacer::NAME.into(),
        description: link_replacer::DESCRIPTION.into(),
        author: None,
        settings: BTreeMap::new(),
        action: None,
    }
}

pub(crate) fn clear_urls() -> Plugin {
    Plugin {
        api_version: 1,
        name: clear_urls::NAME.into(),
        description: clear_urls::DESCRIPTION.into(),
        author: None,
        settings: BTreeMap::new(),
        action: None,
    }
}

pub(crate) fn one_ping_per_dm() -> Plugin {
    Plugin {
        api_version: 1,
        name: one_ping_per_dm::NAME.into(),
        description: one_ping_per_dm::DESCRIPTION.into(),
        author: None,
        settings: one_ping_per_dm::OPTIONS
            .into_iter()
            .map(|(key, label, default)| {
                (
                    key.into(),
                    Setting {
                        label: label.into(),
                        default,
                    },
                )
            })
            .collect(),
        action: None,
    }
}

pub(crate) fn message_click_actions() -> Plugin {
    Plugin {
        api_version: 1,
        name: message_click_actions::NAME.into(),
        description: message_click_actions::DESCRIPTION.into(),
        author: None,
        settings: message_click_actions::OPTIONS
            .into_iter()
            .map(|(key, label, default)| {
                (
                    key.into(),
                    Setting {
                        label: label.into(),
                        default,
                    },
                )
            })
            .collect(),
        action: None,
    }
}

pub(crate) fn volume_multiplier() -> Plugin {
    Plugin {
        api_version: 1,
        name: volume_multiplier::NAME.into(),
        description: volume_multiplier::DESCRIPTION.into(),
        author: None,
        settings: BTreeMap::new(),
        action: None,
    }
}

pub(crate) fn notification_volume() -> Plugin {
    Plugin {
        api_version: 1,
        name: notification_volume::NAME.into(),
        description: notification_volume::DESCRIPTION.into(),
        author: None,
        settings: BTreeMap::new(),
        action: None,
    }
}

pub(crate) fn call_timer() -> Plugin {
    Plugin {
        api_version: 1,
        name: call_timer::NAME.into(),
        description: call_timer::DESCRIPTION.into(),
        author: None,
        settings: BTreeMap::new(),
        action: None,
    }
}

pub(crate) fn disable_call_idle() -> Plugin {
    Plugin {
        api_version: 1,
        name: disable_call_idle::NAME.into(),
        description: disable_call_idle::DESCRIPTION.into(),
        author: None,
        settings: BTreeMap::new(),
        action: None,
    }
}

fn source_parts(source: &str) -> io::Result<(&str, &str)> {
    source
        .trim_start()
        .strip_prefix("/* flarecord")
        .and_then(|body| body.split_once("*/"))
        .ok_or_else(|| io::Error::other("missing Flarecord plugin manifest"))
}

pub(crate) fn run(source: &str, saved: &BTreeMap<String, bool>) -> io::Result<String> {
    let plugin = inspect(source)?;
    let (_, script) = source_parts(source)?;
    let runtime = Runtime::new().map_err(js_error)?;
    runtime.set_memory_limit(8 * 1024 * 1024);
    runtime.set_max_stack_size(256 * 1024);
    let deadline = Instant::now() + Duration::from_millis(50);
    runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&runtime).map_err(js_error)?;
    context.with(|ctx| {
        ctx.eval::<(), _>(
            r#"
            let action;
            Object.defineProperty(globalThis, "flarecord", {
                value: Object.freeze({
                    registerAction(callback) {
                        if (action !== undefined || typeof callback !== "function")
                            throw new Error("Expected one action function");
                        action = callback;
                    }
                })
            });
        "#,
        )
        .map_err(js_error)?;
        ctx.eval::<(), _>(script).map_err(js_error)?;
        let action: Function = ctx.eval("action").map_err(js_error)?;
        let options = Object::new_proto(ctx.clone(), None).map_err(js_error)?;
        for (key, setting) in &plugin.settings {
            options
                .set(
                    key.as_str(),
                    saved.get(key).copied().unwrap_or(setting.default),
                )
                .map_err(js_error)?;
        }
        let message: String = action.call((options,)).map_err(js_error)?;
        if message.len() > 512 {
            return Err(io::Error::other("plugin message exceeds 512 bytes"));
        }
        Ok(message)
    })
}

fn js_error(error: rquickjs::Error) -> io::Error {
    if error.is_exception() {
        io::Error::other("plugin raised an exception or exceeded its time limit")
    } else {
        io::Error::other(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn action_uses_saved_settings_and_runtime_interrupts() {
        let example = r#"/* flarecord
        {
            "apiVersion": 1,
            "name": "Test action",
            "description": "Runtime test fixture",
            "settings": { "short": { "label": "Short output", "default": false } },
            "action": { "label": "Run" }
        }
        */
        flarecord.registerAction(settings => settings.short ? "short" : "long");"#;
        assert_eq!(inspect(example).unwrap().name, "Test action");
        assert_eq!(run(example, &BTreeMap::new()).unwrap(), "long");
        assert_eq!(
            run(example, &BTreeMap::from([("short".into(), true)])).unwrap(),
            "short"
        );
        let manifest = example.split_once("*/").unwrap().0;
        let infinite = format!("{manifest}*/ while (true) {{}}");
        assert!(inspect(&infinite).is_ok());
        assert!(run(&infinite, &BTreeMap::new()).is_err());
        let filesystem = format!("{manifest}*/ require('fs')");
        assert!(run(&filesystem, &BTreeMap::new()).is_err());
    }
}
