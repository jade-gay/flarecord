use std::ffi::c_void;
use std::io;
use std::time::Instant;

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};

mod native;

pub(crate) const ID: &str = "builtin/call-timer";
pub(crate) const NAME: &str = "CallTimer";
pub(crate) const DESCRIPTION: &str =
    "Show the elapsed time below the voice or video connection status.";

#[derive(Default)]
struct Call {
    channel: Option<u64>,
    started: Option<Instant>,
}

impl Call {
    fn observe(&mut self, channel: Option<u64>, connected: bool, now: Instant) {
        if self.channel != channel || (channel.is_none() && !connected) {
            self.channel = channel;
            self.started = None;
        }
        if connected {
            self.started.get_or_insert(now);
        }
    }

    fn elapsed(&self, now: Instant) -> Option<u64> {
        self.started
            .map(|start| now.duration_since(start).as_secs())
    }
}

pub(crate) fn supported(build: NativeBuild) -> bool {
    native::supported(build)
}

pub(crate) fn installed() -> bool {
    native::installed()
}

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    saved: Option<&PluginPreferences>,
) -> io::Result<()> {
    native::install(base, build, saved.is_some_and(|plugin| plugin.enabled))
}

pub(crate) unsafe fn update(
    app: *mut c_void,
    edit: impl FnOnce(&mut PluginPreferences),
) -> io::Result<()> {
    if !native::installed() {
        return Err(io::Error::other("CallTimer could not initialize."));
    }
    let enabled = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(plugin.enabled)
    })?;
    unsafe { native::update(app, enabled) };
    Ok(())
}

fn duration(seconds: u64) -> String {
    let days = seconds / 86_400;
    let hours = seconds / 3600 % 24;
    let minutes = seconds / 60 % 60;
    let seconds = seconds % 60;
    let mut text = String::new();
    if days != 0 {
        text.push_str(&format!("{days}d "));
    }
    if days != 0 || hours != 0 {
        text.push_str(&format!("{hours}h "));
    }
    if days != 0 || hours != 0 || minutes != 0 {
        text.push_str(&format!("{minutes}m "));
    }
    text.push_str(&format!("{seconds}s"));
    text
}

pub(crate) unsafe fn watch_updater(app: *mut c_void, visible: bool) {
    unsafe { native::watch_updater(app, visible) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn formats_duration_in_readable_units() {
        assert_eq!(duration(0), "0s");
        assert_eq!(duration(83), "1m 23s");
        assert_eq!(duration(3_661), "1h 1m 1s");
        assert_eq!(duration(86_403), "1d 0h 0m 3s");
    }

    #[test]
    fn follows_the_channel_and_keeps_time_through_a_reconnect() {
        let mut call = Call::default();
        let now = Instant::now();
        let later = now + Duration::from_secs(90);
        call.observe(Some(1), false, now);
        assert_eq!(call.elapsed(now), None);
        call.observe(Some(1), true, now);
        call.observe(Some(1), false, later);
        call.observe(Some(1), true, later);
        assert_eq!(call.elapsed(later), Some(90));
        call.observe(Some(2), true, later);
        assert_eq!(call.elapsed(later), Some(0));
        call.observe(None, false, later);
        assert_eq!(call.elapsed(later), None);
    }

    #[test]
    fn a_connected_panel_can_start_before_a_channel_id_is_available() {
        let mut call = Call::default();
        let now = Instant::now();
        call.observe(None, true, now);
        assert_eq!(call.elapsed(now), Some(0));
        call.observe(None, false, now);
        assert_eq!(call.elapsed(now), None);
    }
}
