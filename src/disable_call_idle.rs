use std::ffi::c_void;
use std::io;
use std::mem::transmute;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};
use crate::{PROT_READ, PROT_WRITE, getpagesize, mprotect};

pub(crate) const ID: &str = "builtin/disable-call-idle";
pub(crate) const NAME: &str = "DisableCallIdle";
pub(crate) const DESCRIPTION: &str =
    "Stay in solo DM calls and prevent automatic server AFK moves and idle disconnects.";

// These three Future<Output = ()> vtables dispatch the solo DM timeout,
// server AFK move, and server AFK disconnect. SysV returns Poll::Ready(()) as
// zero and Poll::Pending as one. Phoenix retains ownership of each future.
type Poll = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void) -> u8;

static ORIGINALS: OnceLock<[Poll; 3]> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
static INSTALLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    saved: Option<&PluginPreferences>,
) -> io::Result<()> {
    let targets = match build {
        NativeBuild::V101321 => [
            (0x18622df8, 0x15183fc0, 0x38),
            (0x185b8d38, 0x14449e1d, 0x38),
            (0x185b8d58, 0x1444a257, 0x48),
        ],
        NativeBuild::V101652 => [
            (0x19ad4c58, 0x162ef1e0, 0x38),
            (0x19a6caa8, 0x1542cd08, 0x38),
            (0x19a6cac8, 0x1542d176, 0x48),
        ],
        NativeBuild::Unknown => {
            return Err(io::Error::other("unverified Phoenix call idle timers"));
        }
    };
    let hooks = [dm_timeout as Poll, afk_move as Poll, afk_disconnect as Poll];
    let page_size = unsafe { getpagesize() } as usize;
    unsafe {
        // Check the relocated poll target and the vtable's size and alignment
        // before changing any slots. Each entry is in the checked ELF's RELRO.
        for (offset, target, size) in targets {
            let slot = ptr::with_exposed_provenance::<usize>(base + offset);
            if slot.read() != base + target || slot.sub(2).read() != size || slot.sub(1).read() != 8
            {
                return Err(io::Error::other("unexpected Phoenix call idle vtable"));
            }
        }
        let originals = targets.map(|(_, target, _)| transmute::<usize, Poll>(base + target));
        ORIGINALS.get_or_init(|| originals);
        for (index, ((offset, _, _), hook)) in targets.into_iter().zip(hooks).enumerate() {
            if let Err(error) = replace(base + offset, hook, page_size) {
                for (previous, original) in targets[..index].iter().zip(originals) {
                    if replace(base + previous.0, original, page_size).is_err() {
                        eprintln!("Flarecord: could not restore call idle vtables");
                        std::process::exit(1);
                    }
                }
                return Err(error);
            }
        }
    }
    ENABLED.store(
        saved.is_some_and(|plugin| plugin.enabled),
        Ordering::Relaxed,
    );
    INSTALLED.store(true, Ordering::Release);
    Ok(())
}

unsafe fn replace(address: usize, target: Poll, page_size: usize) -> io::Result<()> {
    let page = ptr::with_exposed_provenance_mut(address / page_size * page_size);
    let slot = ptr::with_exposed_provenance_mut::<Poll>(address);
    unsafe {
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = slot.replace(target);
        if mprotect(page, page_size, PROT_READ) != 0 {
            let error = io::Error::last_os_error();
            slot.write(original);
            if mprotect(page, page_size, PROT_READ) != 0 {
                eprintln!("Flarecord: could not restore call idle page permissions");
                std::process::exit(1);
            }
            return Err(error);
        }
    }
    Ok(())
}

pub(crate) fn update(edit: impl FnOnce(&mut PluginPreferences)) -> io::Result<()> {
    if !INSTALLED.load(Ordering::Acquire) {
        return Err(io::Error::other("DisableCallIdle could not initialize."));
    }
    let enabled = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(plugin.enabled)
    })?;
    ENABLED.store(enabled, Ordering::Relaxed);
    Ok(())
}

unsafe fn poll(index: usize, future: *mut c_void, context: *mut c_void) -> u8 {
    if ENABLED.load(Ordering::Relaxed) {
        // Complete without polling the timer or touching its captures.
        // The host executor drops the future through its original vtable.
        0
    } else {
        unsafe { ORIGINALS.get().expect("installed call idle timers")[index](future, context) }
    }
}

unsafe extern "C-unwind" fn dm_timeout(future: *mut c_void, context: *mut c_void) -> u8 {
    unsafe { poll(0, future, context) }
}

unsafe extern "C-unwind" fn afk_move(future: *mut c_void, context: *mut c_void) -> u8 {
    unsafe { poll(1, future, context) }
}

unsafe extern "C-unwind" fn afk_disconnect(future: *mut c_void, context: *mut c_void) -> u8 {
    unsafe { poll(2, future, context) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_timers_complete_without_polling_and_disabled_timers_forward() {
        unsafe extern "C-unwind" fn original(future: *mut c_void, context: *mut c_void) -> u8 {
            unsafe {
                *future.cast::<u8>() += 1;
                *context.cast::<u8>()
            }
        }
        ORIGINALS.set([original; 3]).unwrap();
        let mut polls = 0_u8;
        let mut pending = 1_u8;
        for hook in [dm_timeout as Poll, afk_move as Poll, afk_disconnect as Poll] {
            ENABLED.store(true, Ordering::Relaxed);
            assert_eq!(unsafe { hook(ptr::null_mut(), ptr::null_mut()) }, 0);
            ENABLED.store(false, Ordering::Relaxed);
            assert_eq!(
                unsafe {
                    hook(
                        ptr::from_mut(&mut polls).cast(),
                        ptr::from_mut(&mut pending).cast(),
                    )
                },
                1
            );
        }
        assert_eq!(polls, 3);
    }
}
