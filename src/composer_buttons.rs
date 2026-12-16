use std::ffi::c_void;
use std::io;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::client::NativeBuild;
use crate::preferences::{PluginPreferences, Preferences};
use crate::{PROT_READ, PROT_WRITE, getpagesize, mprotect};

pub(crate) const ID: &str = "builtin/hide-composer-buttons";
pub(crate) const NAME: &str = "Hide Composer Buttons";
pub(crate) const DESCRIPTION: &str =
    "Hide the Nitro gift, GIF, sticker, emoji, and Apps & Commands buttons in the message box.";

pub(crate) struct Button {
    pub key: &'static str,
    pub label: &'static str,
    wrapper: RenderButton,
}

// Indexed by Phoenix's composer button kind.
pub(crate) const BUTTONS: [Button; 5] = [
    Button {
        key: "gift",
        label: "Hide Nitro gift button",
        wrapper: render_button::<0>,
    },
    Button {
        key: "gif",
        label: "Hide GIF button",
        wrapper: render_button::<1>,
    },
    Button {
        key: "sticker",
        label: "Hide sticker button",
        wrapper: render_button::<2>,
    },
    Button {
        key: "emoji",
        label: "Hide emoji button",
        wrapper: render_button::<3>,
    },
    Button {
        key: "apps",
        label: "Hide Apps & Commands button",
        wrapper: render_button::<4>,
    },
];

type RenderButton = unsafe extern "C-unwind" fn(
    *mut usize,
    *mut c_void,
    *const c_void,
    *mut c_void,
    *mut c_void,
) -> *mut usize;
type RegisterButton = unsafe extern "C-unwind" fn(*mut c_void, RenderButton, u8, *const c_void);
type RefreshWindows = unsafe extern "C-unwind" fn(*mut c_void);

struct Registration {
    renderers: [usize; BUTTONS.len()],
    original: RegisterButton,
    refresh_windows: RefreshWindows,
    hidden: AtomicU8,
}

static REGISTRATION: OnceLock<Registration> = OnceLock::new();

fn hidden_buttons(preferences: Option<&PluginPreferences>) -> u8 {
    let Some(preferences) = preferences.filter(|prefs| prefs.enabled) else {
        return 0;
    };
    let mut hidden = 0;
    for (kind, button) in BUTTONS.iter().enumerate() {
        if preferences.options.get(button.key).copied().unwrap_or(true) {
            hidden |= 1 << kind;
        }
    }
    hidden
}

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    preferences: Option<&PluginPreferences>,
) -> io::Result<()> {
    let (register_slot, register, refresh_slot, refresh, renderers) = match build {
        NativeBuild::V101321 => (
            0x18951e68,
            0xf40ee94,
            0x18b72660,
            0x1412bfc0,
            [0xbd6e226, 0xcf09d01, 0xcf0acd9, 0xcf0a461, 0xdc3c881],
        ),
        NativeBuild::V101652 => (
            0x19df63a0,
            0xf44cbea,
            0x19fcedb8,
            0x150e1280,
            [0xbae4b66, 0xce3e40a, 0xce3f618, 0xce3ebf4, 0xddb3d19],
        ),
        NativeBuild::Unknown => return Err(io::Error::other("unverified Phoenix composer")),
    };
    let address = base + register_slot;
    let slot = ptr::with_exposed_provenance_mut::<RegisterButton>(address);
    let refresh_slot = ptr::with_exposed_provenance::<RefreshWindows>(base + refresh_slot);
    let page_size = unsafe { getpagesize() } as usize;
    let page = ptr::with_exposed_provenance_mut(address / page_size * page_size);

    // The launcher has checked the build. This resolved slot is in RELRO and
    // the constructor runs before Phoenix registers the composer renderers.
    unsafe {
        if slot.cast::<usize>().read() != base + register {
            return Err(io::Error::other(
                "unexpected composer button registration target",
            ));
        }
        if refresh_slot.cast::<usize>().read() != base + refresh {
            return Err(io::Error::other("unexpected GPUI window refresh target"));
        }
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        let original = slot.read();
        slot.write(register_button);
        if mprotect(page, page_size, PROT_READ) != 0 {
            slot.write(original);
            let error = io::Error::last_os_error();
            mprotect(page, page_size, PROT_READ);
            return Err(error);
        }
        REGISTRATION.get_or_init(|| Registration {
            renderers: renderers.map(|offset| base + offset),
            original,
            refresh_windows: refresh_slot.read(),
            hidden: AtomicU8::new(hidden_buttons(preferences)),
        });
    }
    Ok(())
}

unsafe extern "C-unwind" fn register_button(
    registry: *mut c_void,
    render: RenderButton,
    kind: u8,
    caller: *const c_void,
) {
    let registration = REGISTRATION.get().expect("installed composer plugin");
    let render = registration.wrapper(kind, render);
    unsafe { (registration.original)(registry, render, kind, caller) };
}

impl Registration {
    fn wrapper(&self, kind: u8, render: RenderButton) -> RenderButton {
        let kind = usize::from(kind);
        if self.renderers.get(kind) == Some(&(render as usize)) {
            BUTTONS[kind].wrapper
        } else {
            render
        }
    }

    unsafe fn publish(&self, app: *mut c_void, hidden: u8) {
        if self.hidden.swap(hidden, Ordering::Relaxed) != hidden {
            // GPUI processes this effect after the current Settings event and
            // refreshes cached views in its windows on the next frame.
            unsafe { (self.refresh_windows)(app) };
        }
    }
}

// Called by the catalog on the GPUI thread with the App for this event.
pub(crate) unsafe fn update(
    app: *mut c_void,
    edit: impl FnOnce(&mut PluginPreferences),
) -> io::Result<()> {
    let registration = REGISTRATION
        .get()
        .ok_or_else(|| io::Error::other("The composer plugin could not initialize."))?;
    let hidden = Preferences::try_update(|preferences| {
        let plugin = preferences.plugins.entry(ID.into()).or_default();
        edit(plugin);
        Ok(hidden_buttons(Some(plugin)))
    })?;
    unsafe { registration.publish(app, hidden) };
    Ok(())
}

unsafe extern "C-unwind" fn render_button<const KIND: usize>(
    output: *mut usize,
    composer: *mut c_void,
    props: *const c_void,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut usize {
    let registration = REGISTRATION.get().expect("installed composer plugin");
    if registration.hidden.load(Ordering::Relaxed) & (1 << KIND) == 0 {
        let address = registration.renderers[KIND];
        // Registration matched the original function for this kind.
        let original = unsafe { std::mem::transmute::<usize, RenderButton>(address) };
        return unsafe { original(output, composer, props, window, context) };
    }
    // These renderers return Option<AnyElement> through this output slot.
    // Phoenix represents None by zeroing its first word.
    unsafe { output.write(0) };
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_again_after_toggling_visibility() {
        let registration = REGISTRATION.get_or_init(|| Registration {
            renderers: [stub_button as RenderButton as usize, 0, 0, 0, 0],
            original: register_button,
            refresh_windows: count_refresh,
            hidden: AtomicU8::new(0),
        });
        let render = registration.wrapper(0, stub_button);
        assert!(ptr::fn_addr_eq(render, BUTTONS[0].wrapper));
        assert!(ptr::fn_addr_eq(
            registration.wrapper(1, stub_button),
            stub_button as RenderButton,
        ));

        let mut refreshes = 0u32;
        let app = (&raw mut refreshes).cast();
        let mut prefs = PluginPreferences::default();
        let draw = |hidden| {
            let mut element = [usize::MAX; 2];
            let output = element.as_mut_ptr();
            let returned = unsafe {
                registration.publish(app, hidden);
                render(
                    output,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            assert_eq!(returned, output);
            element
        };
        assert_eq!(draw(hidden_buttons(Some(&prefs))), [1, usize::MAX]);
        prefs.enabled = true;
        assert_eq!(draw(hidden_buttons(Some(&prefs))), [0, usize::MAX]);
        prefs.enabled = false;
        assert_eq!(draw(hidden_buttons(Some(&prefs))), [1, usize::MAX]);
        prefs.enabled = true;
        assert_eq!(draw(hidden_buttons(Some(&prefs))), [0, usize::MAX]);
        let hidden = hidden_buttons(Some(&prefs));
        prefs.options.insert("apps".into(), false);
        assert_eq!(hidden ^ hidden_buttons(Some(&prefs)), 1 << 4);
        assert_eq!(draw(hidden_buttons(Some(&prefs))), [0, usize::MAX]);
        prefs.options.insert("gift".into(), false);
        assert_eq!(draw(hidden_buttons(Some(&prefs))), [1, usize::MAX]);
        assert_eq!(draw(hidden_buttons(Some(&prefs))), [1, usize::MAX]);
        assert_eq!(refreshes, 5);
    }

    unsafe extern "C-unwind" fn stub_button(
        output: *mut usize,
        _: *mut c_void,
        _: *const c_void,
        _: *mut c_void,
        _: *mut c_void,
    ) -> *mut usize {
        unsafe { output.write(1) };
        output
    }

    unsafe extern "C-unwind" fn count_refresh(app: *mut c_void) {
        unsafe { *app.cast::<u32>() += 1 };
    }
}
