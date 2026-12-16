use std::arch::global_asm;
use std::io;
use std::ptr;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};
use crate::{PROT_EXEC, PROT_READ, PROT_WRITE, getpagesize, mprotect};

pub(crate) const ID: &str = "builtin/notification-volume";
pub(crate) const NAME: &str = "NotificationVolume";
pub(crate) const DESCRIPTION: &str =
    "Set a separate volume for messages, call sounds, and other in-app effects.";
pub(crate) const DEFAULT: f32 = 100.0;

// Whole instructions from the shared in-app player. The shim replays these
// before returning to Phoenix's original stack frame and unwind information.
const PROLOGUE: [u8; 13] = [
    0x55, 0x41, 0x57, 0x41, 0x56, 0x53, 0x48, 0x81, 0xec, 0xa8, 0x00, 0x00, 0x00,
];

static GAIN: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static RESUME: AtomicUsize = AtomicUsize::new(0);

global_asm!(
    ".hidden flarecord_sound_play",
    ".type flarecord_sound_play, @function",
    "flarecord_sound_play:",
    // Immediate and delayed effects both supply the already-clamped gain
    // in xmm0. Preserve the integer registers and stack arguments.
    "mulss xmm0, dword ptr [rip + {gain}]",
    "push rbp",
    "push r15",
    "push r14",
    "push rbx",
    "sub rsp, 0xa8",
    "jmp qword ptr [rip + {resume}]",
    ".size flarecord_sound_play, . - flarecord_sound_play",
    gain = sym GAIN,
    resume = sym RESUME,
);

unsafe extern "C" {
    fn flarecord_sound_play();
}

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    saved: Option<&PluginPreferences>,
) -> io::Result<()> {
    let player = match build {
        NativeBuild::V101321 => 0x111abaa5,
        NativeBuild::V101652 => 0x12097d96,
        NativeBuild::Unknown => return Err(io::Error::other("unverified Phoenix sound player")),
    };
    let address = base + player;
    let entry = ptr::with_exposed_provenance_mut::<[u8; PROLOGUE.len()]>(address);
    let page_size = unsafe { getpagesize() } as usize;
    let start = address / page_size * page_size;
    let end = (address + PROLOGUE.len()).div_ceil(page_size) * page_size;
    let page = ptr::with_exposed_provenance_mut(start);

    // movabs r11, shim; jmp r11. This entry does not read r11.
    let mut jump = [0x49, 0xbb, 0, 0, 0, 0, 0, 0, 0, 0, 0x41, 0xff, 0xe3];
    jump[2..10].copy_from_slice(&(flarecord_sound_play as *const () as usize).to_le_bytes());
    // The constructor has verified the ELF and Phoenix has yet to start audio
    // workers. Only the player's entry is changed, in its private mapping.
    unsafe {
        if entry.read() != PROLOGUE {
            return Err(io::Error::other("unexpected Phoenix sound player"));
        }
        if mprotect(page, end - start, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        GAIN.store(gain(saved).to_bits(), Ordering::Relaxed);
        RESUME.store(address + PROLOGUE.len(), Ordering::Relaxed);
        entry.write(jump);
        if mprotect(page, end - start, PROT_READ | PROT_EXEC) != 0 {
            let error = io::Error::last_os_error();
            entry.write(PROLOGUE);
            RESUME.store(0, Ordering::Relaxed);
            if mprotect(page, end - start, PROT_READ | PROT_EXEC) != 0 {
                // Phoenix cannot safely continue with a non-executable text page.
                eprintln!(
                    "Flarecord: could not restore sound player permissions: {}",
                    io::Error::last_os_error()
                );
                std::process::exit(1);
            }
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn update(edit: impl FnOnce(&mut PluginPreferences)) -> io::Result<()> {
    if RESUME.load(Ordering::Relaxed) == 0 {
        return Err(io::Error::other("NotificationVolume could not initialize."));
    }
    let saved = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(gain(Some(plugin)))
    })?;
    GAIN.store(saved.to_bits(), Ordering::Relaxed);
    Ok(())
}

pub(crate) fn volume(saved: Option<&PluginPreferences>) -> f32 {
    saved
        .and_then(|plugin| plugin.notification_volume)
        .filter(|value| value.is_finite())
        .map_or(DEFAULT, |value| value.clamp(0.0, DEFAULT))
}

fn gain(saved: Option<&PluginPreferences>) -> f32 {
    volume(saved.filter(|plugin| plugin.enabled)) / DEFAULT
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_uses_saved_volume_only_when_enabled() {
        let mut saved: PluginPreferences =
            serde_json::from_str(r#"{"enabled":true,"options":{}}"#).unwrap();
        assert_eq!(gain(Some(&saved)), 1.0);
        saved.notification_volume = Some(32.5);
        assert_eq!(gain(Some(&saved)), 0.325);
        saved.enabled = false;
        assert_eq!(gain(Some(&saved)), 1.0);
        assert_eq!(volume(Some(&saved)), 32.5);
        saved.enabled = true;
        saved.notification_volume = Some(-4.0);
        assert_eq!(gain(Some(&saved)), 0.0);
        saved.notification_volume = Some(123.0);
        assert_eq!(gain(Some(&saved)), 1.0);
    }
}
