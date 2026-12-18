mod native;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};

pub(crate) const ID: &str = "builtin/volume-multiplier";
pub(crate) const NAME: &str = "VolumeMultiplier";
pub(crate) const DESCRIPTION: &str =
    "Extend user voice and screenshare volume sliders above Discord’s normal maximum.";
pub(crate) const DEFAULT: f32 = 2.0;
pub(crate) const MIN: f32 = 1.0;
pub(crate) const MAX: f32 = 5.0;

// Phoenix's voice and stream sliders both normally end at 200%.
static LIMIT: AtomicU32 = AtomicU32::new(200.0_f32.to_bits());
static INSTALLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    saved: Option<&PluginPreferences>,
) -> io::Result<()> {
    native::install(base, build)?;
    publish(saved);
    INSTALLED.store(true, Ordering::Release);
    Ok(())
}

pub(crate) fn update(edit: impl FnOnce(&mut PluginPreferences)) -> io::Result<()> {
    if !INSTALLED.load(Ordering::Acquire) {
        return Err(io::Error::other("VolumeMultiplier could not initialize."));
    }
    let limit = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(effective_limit(Some(plugin)))
    })?;
    LIMIT.store(limit.to_bits(), Ordering::Relaxed);
    Ok(())
}

pub(crate) fn normalize(value: f32) -> f32 {
    if value.is_finite() {
        (value.clamp(MIN, MAX) * 2.0).round() / 2.0
    } else {
        DEFAULT
    }
}

pub(crate) fn multiplier(saved: Option<&PluginPreferences>) -> f32 {
    normalize(
        saved
            .and_then(|plugin| plugin.volume_multiplier)
            .unwrap_or(DEFAULT),
    )
}

fn effective_limit(saved: Option<&PluginPreferences>) -> f32 {
    200.0
        * if saved.is_some_and(|plugin| plugin.enabled) {
            multiplier(saved)
        } else {
            1.0
        }
}

fn publish(saved: Option<&PluginPreferences>) {
    LIMIT.store(effective_limit(saved).to_bits(), Ordering::Relaxed);
}

fn limit() -> f32 {
    f32::from_bits(LIMIT.load(Ordering::Relaxed))
}

// Above unity Phoenix uses the inverse of its decibel volume curve. Its
// stock formatter caps this result at 200 even though the audio setter accepts
// the larger amplitude. Keep the original converter for the normal range.
fn extended_percent(amplitude: f32, maximum: f32) -> f32 {
    ((1.0 + (f64::from(amplitude) / 100.0).log10() * 20.0 / 6.0) * 100.0).min(f64::from(maximum))
        as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_build_is_rejected_without_native_access() {
        assert!(native::install(0, NativeBuild::Unknown).is_err());
    }

    #[test]
    fn multiplier_is_bounded_snapped_and_disabled_by_default() {
        let mut saved: PluginPreferences = serde_json::from_str(r#"{"enabled":true}"#).unwrap();
        assert_eq!(effective_limit(None), 200.0);
        assert_eq!(effective_limit(Some(&saved)), 400.0);
        saved.volume_multiplier = Some(3.5);
        assert_eq!(effective_limit(Some(&saved)), 700.0);
        saved.enabled = false;
        assert_eq!(effective_limit(Some(&saved)), 200.0);
        assert_eq!(multiplier(Some(&saved)), 3.5);
        for (value, expected) in [
            (-1.0, 1.0),
            (1.24, 1.0),
            (1.26, 1.5),
            (20.0, 5.0),
            (f32::NAN, 2.0),
            (f32::INFINITY, 2.0),
        ] {
            assert_eq!(normalize(value), expected);
        }
        let json = serde_json::to_string(&saved).unwrap();
        let restored: PluginPreferences = serde_json::from_str(&json).unwrap();
        assert_eq!(multiplier(Some(&restored)), 3.5);
    }

    #[test]
    fn boosted_percent_round_trips_phoenix_decibel_curve() {
        for percent in [200.0_f32, 250.0, 400.0, 700.0, 1000.0] {
            let amplitude =
                (10.0_f64.powf((f64::from(percent) / 100.0 - 1.0) * 6.0 / 20.0) * 100.0) as f32;
            assert!((extended_percent(amplitude, 1000.0) - percent).abs() < 0.001);
        }
        assert_eq!(extended_percent(100_000.0, 400.0), 400.0);
    }
}
