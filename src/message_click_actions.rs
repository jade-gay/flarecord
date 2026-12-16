use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};

mod native;

pub(crate) const ID: &str = "builtin/message-click-actions";
pub(crate) const NAME: &str = "MessageClickActions";
pub(crate) const DESCRIPTION: &str =
    "Hold Backspace and click to delete, double click to edit/reply";

const ENABLED: u8 = 1;
const DELETE: u8 = 2;
const EDIT: u8 = 4;
const REPLY: u8 = 8;
const MODIFIER: u8 = 16;

pub(crate) const OPTIONS: [(&str, &str, bool); 4] = [
    (
        "enableDeleteOnClick",
        "Enable delete on click while holding backspace",
        true,
    ),
    (
        "enableDoubleClickToEdit",
        "Enable double click to edit",
        true,
    ),
    (
        "enableDoubleClickToReply",
        "Enable double click to reply",
        true,
    ),
    (
        "requireModifier",
        "Only do double click actions when shift/ctrl is held",
        false,
    ),
];

static OPTIONS_MASK: AtomicU8 = AtomicU8::new(0);

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    saved: Option<&PluginPreferences>,
) -> io::Result<()> {
    native::install(base, build)?;
    OPTIONS_MASK.store(options_mask(saved), Ordering::Relaxed);
    Ok(())
}

pub(crate) unsafe fn update(
    app: *mut c_void,
    edit: impl FnOnce(&mut PluginPreferences),
) -> io::Result<()> {
    if !native::installed() {
        return Err(io::Error::other(
            "MessageClickActions could not initialize.",
        ));
    }
    let options = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(options_mask(Some(plugin)))
    })?;
    let previous = OPTIONS_MASK.swap(options, Ordering::Relaxed);
    if (previous ^ options) & ENABLED != 0 {
        // Invalidate cached message rows after the current Settings event.
        unsafe { native::refresh(app) };
    }
    Ok(())
}

fn options_mask(saved: Option<&PluginPreferences>) -> u8 {
    let Some(saved) = saved.filter(|plugin| plugin.enabled) else {
        return 0;
    };
    OPTIONS
        .into_iter()
        .zip([DELETE, EDIT, REPLY, MODIFIER])
        .fold(ENABLED, |mask, ((key, _, default), bit)| {
            if saved.options.get(key).copied().unwrap_or(default) {
                mask | bit
            } else {
                mask
            }
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gesture {
    Delete,
    Edit,
    Reply { suppress_mention: bool },
}

impl Gesture {
    fn option(self) -> u8 {
        match self {
            Self::Delete => DELETE,
            Self::Edit => EDIT,
            Self::Reply { .. } => REPLY,
        }
    }
}

fn gesture(
    options: u8,
    clicks: usize,
    backspace: bool,
    ctrl: bool,
    shift: bool,
    own_message: bool,
) -> Option<Gesture> {
    if options & ENABLED == 0 {
        return None;
    }
    let require_modifier = options & MODIFIER != 0;
    let gesture = if backspace && clicks != 0 {
        Gesture::Delete
    } else if clicks >= 2 && (!require_modifier || ctrl || shift) {
        if own_message {
            Gesture::Edit
        } else {
            Gesture::Reply {
                suppress_mention: shift && !require_modifier,
            }
        }
    } else {
        return None;
    };
    (options & gesture.option() != 0).then_some(gesture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gestures_follow_vencord_options() {
        let mut saved = PluginPreferences {
            enabled: true,
            ..Default::default()
        };
        let defaults = options_mask(Some(&saved));
        assert_eq!(defaults, ENABLED | DELETE | EDIT | REPLY);
        assert_eq!(
            gesture(defaults, 1, true, false, false, true),
            Some(Gesture::Delete)
        );
        assert_eq!(
            gesture(defaults, 2, false, false, true, false),
            Some(Gesture::Reply {
                suppress_mention: true
            })
        );
        saved.options.insert(OPTIONS[0].0.into(), false);
        saved.options.insert(OPTIONS[3].0.into(), true);
        let options = options_mask(Some(&saved));
        assert_eq!(gesture(options, 2, true, true, false, true), None);
        assert_eq!(gesture(options, 2, false, false, false, true), None);
        assert_eq!(
            gesture(options, 2, false, true, false, true),
            Some(Gesture::Edit)
        );
        assert_eq!(
            gesture(options, 2, false, false, true, false),
            Some(Gesture::Reply {
                suppress_mention: false
            })
        );
        assert_eq!(gesture(0, 2, false, true, false, false), None);
    }
}
