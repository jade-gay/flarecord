use std::ffi::c_void;
use std::io;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};
use crate::{PROT_READ, PROT_WRITE, getpagesize, mprotect};

pub(crate) const ID: &str = "builtin/one-ping-per-dm";
pub(crate) const NAME: &str = "OnePingPerDM";
pub(crate) const DESCRIPTION: &str =
    "Play one message sound per unread DM conversation. Reading the conversation resets the limit.";

const ENABLED: u8 = 1;
const DIRECT: u8 = 1 << 1;
const GROUP: u8 = 1 << 2;
const MENTIONS: u8 = 1 << 3;
const EVERYONE: u8 = 1 << 4;

pub(crate) const OPTIONS: [(&str, &str, bool); 4] = [
    ("direct_dms", "Limit sounds in direct DMs", true),
    ("group_dms", "Limit sounds in group DMs", true),
    ("allow_mentions", "Allow sounds for direct @mentions", false),
    (
        "allow_everyone",
        "Allow sounds for @everyone and @here in group DMs",
        false,
    ),
];

const CHANNEL_MAP: usize = 0x3c50;
const CHANNEL_KIND: usize = 0xbc;
const MESSAGE_CHANNEL: usize = 0x1f0;
// The alert receives a borrowed Message, past the Arc reference-count header.
const MESSAGE_ID: usize = 0x1e8;
const MESSAGE_MENTIONS_EVERYONE: usize = 0x2a9;
const DIRECT_DM: u16 = 1;
const GROUP_DM: u16 = 3;

// The alert policy returns a borrowed sound name and four notification bytes.
// Phoenix checks the name pointer before preparing audio. A null pointer keeps
// its ordinary visual notification path and leaves the policy bytes intact.
#[repr(C)]
struct Alert {
    sound: *const u8,
    sound_len: MaybeUninit<usize>,
    notification: [u8; 4],
}

// The inbox selector writes tag 1 and the first unread ID, tag 0 for no
// unread ID, or tag 2 for an absent entry. Only the selected fields are read.
#[repr(C)]
struct Unread {
    tag: MaybeUninit<u64>,
    first: MaybeUninit<u64>,
    rest: [MaybeUninit<u64>; 3],
}

type AlertPolicy = unsafe extern "C-unwind" fn(
    *mut Alert,
    *const c_void,
    *const c_void,
    *const c_void,
    u8,
) -> *mut Alert;
type FindChannel = unsafe extern "C-unwind" fn(*const c_void, *const u64) -> *const c_void;
type FindUnread = unsafe extern "C-unwind" fn(*mut Unread, *const c_void, u64, u64) -> *mut Unread;
type MentionKind = unsafe extern "C-unwind" fn(*const c_void, *const c_void, u8, u8) -> u8;

struct Native {
    alert: AlertPolicy,
    channel: FindChannel,
    unread: FindUnread,
    mention: MentionKind,
    channel_map: usize,
}

static NATIVE: OnceLock<Native> = OnceLock::new();
static OPTIONS_MASK: AtomicU8 = AtomicU8::new(0);

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    saved: Option<&PluginPreferences>,
) -> io::Result<()> {
    let (alert, channel, unread, mention, channel_map) = match build {
        NativeBuild::V101321 => (
            (0x18bb05f8, 0x17594960),
            (0x188fb708, 0x174c3bb0),
            (0x18967440, 0x1746a570),
            0x175918c0,
            CHANNEL_MAP,
        ),
        NativeBuild::V101652 => (
            (0x1a00af08, 0x189aa9d0),
            (0x19da82c8, 0x188f1590),
            (0x19e085a8, 0x188970c0),
            0x189a7ca0,
            0x3690,
        ),
        NativeBuild::Unknown => return Err(io::Error::other("unverified Phoenix message alerts")),
    };
    let address = base + alert.0;
    let slot = ptr::with_exposed_provenance_mut::<AlertPolicy>(address);
    let page_size = unsafe { getpagesize() } as usize;
    let page = ptr::with_exposed_provenance_mut(address / page_size * page_size);

    // The constructor has checked the ELF build and runs before native
    // notification workers start. Check the relocated targets before writing.
    unsafe {
        for (slot, target) in [alert, channel, unread] {
            if ptr::with_exposed_provenance::<usize>(base + slot).read() != base + target {
                return Err(io::Error::other("unexpected Phoenix notification target"));
            }
        }
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = slot.read();
        slot.write(message_alert);
        if mprotect(page, page_size, PROT_READ) != 0 {
            let error = io::Error::last_os_error();
            slot.write(original);
            mprotect(page, page_size, PROT_READ);
            return Err(error);
        }
        NATIVE.get_or_init(|| Native {
            alert: original,
            channel: ptr::with_exposed_provenance::<FindChannel>(base + channel.0).read(),
            unread: ptr::with_exposed_provenance::<FindUnread>(base + unread.0).read(),
            mention: std::mem::transmute::<usize, MentionKind>(base + mention),
            channel_map,
        });
    }
    OPTIONS_MASK.store(options_mask(saved), Ordering::Relaxed);
    Ok(())
}

pub(crate) fn update(edit: impl FnOnce(&mut PluginPreferences)) -> io::Result<()> {
    if NATIVE.get().is_none() {
        return Err(io::Error::other("OnePingPerDM could not initialize."));
    }
    let options = Preferences::try_update(|prefs| {
        let plugin = prefs.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(options_mask(Some(plugin)))
    })?;
    OPTIONS_MASK.store(options, Ordering::Relaxed);
    Ok(())
}

fn options_mask(saved: Option<&PluginPreferences>) -> u8 {
    let Some(saved) = saved.filter(|plugin| plugin.enabled) else {
        return 0;
    };
    OPTIONS
        .into_iter()
        .zip([DIRECT, GROUP, MENTIONS, EVERYONE])
        .fold(ENABLED, |mask, ((key, _, default), bit)| {
            if saved.options.get(key).copied().unwrap_or(default) {
                mask | bit
            } else {
                mask
            }
        })
}

unsafe extern "C-unwind" fn message_alert(
    output: *mut Alert,
    state: *const c_void,
    message: *const c_void,
    settings: *const c_void,
    desktop: u8,
) -> *mut Alert {
    let native = NATIVE.get().expect("installed notification policy");
    // This call site holds the host state read guard for the lifetime of the
    // message and channel records. The original initializes the sound pointer
    // on every path. Other fields can be uninitialized when sound is absent.
    unsafe {
        let result = (native.alert)(output, state, message, settings, desktop);
        let options = OPTIONS_MASK.load(Ordering::Relaxed);
        let sound = &raw mut (*output).sound;
        if options & ENABLED != 0
            && !sound.read().is_null()
            && native.suppress(options, state, message)
        {
            sound.write(ptr::null());
        }
        result
    }
}

impl Native {
    unsafe fn suppress(&self, options: u8, state: *const c_void, message: *const c_void) -> bool {
        unsafe {
            let channel_id = message.byte_add(MESSAGE_CHANNEL).cast::<u64>().read();
            let channel = (self.channel)(state.byte_add(self.channel_map), &channel_id);
            if channel.is_null() {
                return false;
            }
            let kind = channel.byte_add(CHANNEL_KIND).cast::<u16>().read();
            if !limits_channel(options, kind) {
                return false;
            }
            let group_exception = kind == GROUP_DM
                && options & EVERYONE != 0
                && message
                    .byte_add(MESSAGE_MENTIONS_EVERYONE)
                    .cast::<u8>()
                    .read()
                    != 0;
            // Passing 1 for both flags skips the everyone and role checks.
            // The remaining match (2) is a direct mention of the current user.
            if group_exception
                || options & MENTIONS != 0 && (self.mention)(state, message, 1, 1) == 2
            {
                return false;
            }
            let mut unread = MaybeUninit::<Unread>::uninit();
            // The regular channel selector uses kind 0. It reads Phoenix's
            // current acknowledgement and unread message history under the guard.
            (self.unread)(unread.as_mut_ptr(), state, 0, channel_id);
            let unread = unread.as_ptr();
            let message_id = message.byte_add(MESSAGE_ID).cast::<u64>().read();
            (*unread).tag.assume_init() == 1 && (*unread).first.assume_init() < message_id
        }
    }
}

fn limits_channel(options: u8, kind: u16) -> bool {
    match kind {
        DIRECT_DM => options & DIRECT != 0,
        GROUP_DM => options & GROUP != 0,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scope_covers_both_dm_types_and_preserves_existing_preferences() {
        let mut saved = PluginPreferences {
            enabled: true,
            ..PluginPreferences::default()
        };
        assert_eq!(options_mask(None), 0);
        let defaults = options_mask(Some(&saved));
        assert_eq!(defaults, ENABLED | DIRECT | GROUP);
        assert!(limits_channel(defaults, DIRECT_DM));
        assert!(limits_channel(defaults, GROUP_DM));
        assert!(!limits_channel(defaults, 0));

        saved.options.insert("direct_dms".into(), false);
        saved.options.insert("allow_mentions".into(), true);
        let edited = options_mask(Some(&saved));
        assert!(!limits_channel(edited, DIRECT_DM));
        assert!(limits_channel(edited, GROUP_DM));
        assert_eq!(edited, ENABLED | GROUP | MENTIONS);
        saved.enabled = false;
        assert_eq!(options_mask(Some(&saved)), 0);
    }

    // Synthetic records let the hook's read-state comparison and exemptions
    // run without a signed-in Phoenix account.
    #[repr(C)]
    struct State {
        channel_map_offset: [u8; CHANNEL_MAP],
        kind_offset: [u8; CHANNEL_KIND],
        kind: u16,
        mention: u8,
        unread: Option<u64>,
    }

    #[test]
    fn suppresses_only_later_unread_messages_without_an_exception() {
        unsafe extern "C-unwind" fn alert(
            _: *mut Alert,
            _: *const c_void,
            _: *const c_void,
            _: *const c_void,
            _: u8,
        ) -> *mut Alert {
            unreachable!()
        }
        unsafe extern "C-unwind" fn channel(map: *const c_void, _: *const u64) -> *const c_void {
            map
        }
        unsafe extern "C-unwind" fn unread(
            out: *mut Unread,
            state: *const c_void,
            kind: u64,
            _: u64,
        ) -> *mut Unread {
            assert_eq!(kind, 0);
            unsafe {
                let first = (*state.cast::<State>()).unread;
                (*out).tag.write(u64::from(first.is_some()));
                if let Some(first) = first {
                    (*out).first.write(first);
                }
            }
            out
        }
        unsafe extern "C-unwind" fn mention(
            state: *const c_void,
            _: *const c_void,
            skip_everyone: u8,
            skip_roles: u8,
        ) -> u8 {
            assert_eq!((skip_everyone, skip_roles), (1, 1));
            unsafe { (*state.cast::<State>()).mention }
        }
        let native = Native {
            alert,
            channel,
            unread,
            mention,
            channel_map: CHANNEL_MAP,
        };
        let mut state = State {
            channel_map_offset: [0; CHANNEL_MAP],
            kind_offset: [0; CHANNEL_KIND],
            kind: GROUP_DM,
            mention: 2,
            unread: Some(100),
        };
        let mut message = [0_u64; 0x2b0 / 8];
        // The fixture represents the borrowed record passed into the policy.
        // The same ID in the owning allocation sits 16 bytes farther in.
        message[0x1e8 / 8] = 101;
        let suppress = |options, state: &State, message: &[u64]| unsafe {
            native.suppress(
                options,
                ptr::from_ref(state).cast(),
                message.as_ptr().cast(),
            )
        };
        assert!(suppress(GROUP, &state, &message));
        assert!(!suppress(GROUP | MENTIONS, &state, &message));
        assert!(!suppress(DIRECT, &state, &message));

        let everyone = 1 << (8 * (MESSAGE_MENTIONS_EVERYONE % 8));
        message[MESSAGE_MENTIONS_EVERYONE / 8] = everyone;
        assert!(!suppress(GROUP | EVERYONE, &state, &message));
        state.kind = DIRECT_DM;
        assert!(suppress(DIRECT | EVERYONE, &state, &message));

        state.unread = Some(101);
        assert!(!suppress(DIRECT, &state, &message));
        state.unread = None;
        assert!(!suppress(DIRECT, &state, &message));
    }
}
