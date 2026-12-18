use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::client::NativeBuild;
use crate::preferences::Preferences;

mod native;

pub(crate) const VERSION: &str = env!("CARGO_PKG_VERSION");
pub(crate) const CLOSE: u64 = u64::MAX - 1;
const LOG: &str = include_str!("../CHANGELOG.md");
static OPEN: AtomicBool = AtomicBool::new(false);
thread_local! {
    static ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub(crate) fn notes() -> &'static str {
    release_notes(LOG, VERSION).expect("the release must have an update log entry")
}

fn release_notes<'a>(log: &'a str, version: &str) -> Option<&'a str> {
    let heading = format!("## {version}\n");
    let (_, rest) = log.split_once(&heading)?;
    Some(
        rest.split_once("\n## ")
            .map_or(rest, |(notes, _)| notes)
            .trim(),
    )
}

fn unseen(version: &str, seen: Option<&str>) -> bool {
    seen != Some(version)
}

pub(crate) fn install(base: usize, build: NativeBuild, prefs: &Preferences) -> io::Result<()> {
    native::install(base, build)?;
    OPEN.store(
        unseen(VERSION, prefs.last_seen_version.as_deref()),
        Ordering::Relaxed,
    );
    Ok(())
}

pub(crate) fn visible(window: *mut c_void) -> bool {
    OPEN.load(Ordering::Relaxed) && native::owns_window(window)
}

pub(crate) fn show(app: *mut c_void) {
    OPEN.store(true, Ordering::Relaxed);
    ERROR.with_borrow_mut(|error| *error = None);
    native::refresh(app);
}

pub(crate) fn dismiss(window: *mut c_void, app: *mut c_void) {
    if !visible(window) {
        return;
    }
    match Preferences::update(|prefs| prefs.last_seen_version = Some(VERSION.into())) {
        Ok(()) => {
            OPEN.store(false, Ordering::Relaxed);
            ERROR.with_borrow_mut(|error| *error = None);
        }
        Err(failure) => ERROR
            .with_borrow_mut(|error| *error = Some(format!("Could not save dismissal: {failure}"))),
    }
    native::refresh(app);
    crate::settings::refresh_changelog(window, app);
}

pub(crate) fn error() -> Option<String> {
    ERROR.with_borrow(Clone::clone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_log_matches_this_build_and_stops_at_the_next_release() {
        assert!(notes().contains("ClearURLs"));
        assert!(notes().contains("rule set works offline"));
        assert!(!notes().contains("Discord's embed"));
        assert!(!notes().contains("VolumeMultiplier"));
        assert!(!notes().contains("notification badges"));
        assert!(!notes().contains("14 official Catppuccin Macchiato accent colors"));
        assert!(!notes().contains("Focus Prompt"));
        assert!(!notes().contains("Updater tab"));
        assert!(!notes().contains("Added bundled Catppuccin"));
        assert_eq!(
            release_notes("## 1.0.0\n\nFirst\n\n## 0.9.0\nOlder", "1.0.0"),
            Some("First")
        );
        assert_eq!(release_notes(LOG, "99.0.0"), None);
    }

    #[test]
    fn shows_after_first_install_or_a_version_change() {
        assert!(unseen(VERSION, None));
        assert!(unseen(VERSION, Some("0.1.2")));
        assert!(!unseen(VERSION, Some(VERSION)));
        let old: Preferences = serde_json::from_str(r#"{"theme":"local/test-theme"}"#).unwrap();
        assert!(old.last_seen_version.is_none());
        let mut prefs = old;
        prefs.last_seen_version = Some(VERSION.into());
        let saved: Preferences =
            serde_json::from_slice(&serde_json::to_vec(&prefs).unwrap()).unwrap();
        assert_eq!(saved.last_seen_version.as_deref(), Some(VERSION));
        assert_eq!(saved.theme.as_deref(), Some("local/test-theme"));
    }
}
