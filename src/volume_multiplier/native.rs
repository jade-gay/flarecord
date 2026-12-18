use std::arch::global_asm;
use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::mem::transmute;
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::AtomicUsize;

use super::{LIMIT, extended_percent, limit};
use crate::client::NativeBuild;
use crate::{PROT_EXEC, PROT_READ, PROT_WRITE, getpagesize, mprotect};

type Create = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *const f32) -> *mut c_void;
type Slider = unsafe extern "C-unwind" fn(*mut c_void, *mut c_void, *const u32) -> *mut c_void;
type Convert = unsafe extern "C-unwind" fn(f32) -> f32;
type Get = unsafe extern "C-unwind" fn(*mut c_void, u32, u32) -> EntityValue;

#[repr(C)]
struct EntityValue {
    data: *mut State,
    vtable: *const c_void,
}

#[repr(C)]
struct State {
    tag: u32,
    value: f32,
    range_end: f32,
    min: f32,
    max: f32,
    step: f32,
}

struct Native {
    create: Create,
    slider: Slider,
    convert: Convert,
    get: Get,
}

static NATIVE: OnceLock<Native> = OnceLock::new();
static DRAG_RESUME: AtomicUsize = AtomicUsize::new(0);
static TRACK_RESUME: AtomicUsize = AtomicUsize::new(0);
static FROM_PERCENT: AtomicUsize = AtomicUsize::new(0);
thread_local! {
    // These specialized constructors belong to the main GPUI App, as do the
    // catalog slider entities. Only access them on that App's UI thread.
    static APP: Cell<*mut c_void> = const { Cell::new(ptr::null_mut()) };
}

global_asm!(
    ".hidden flarecord_stream_volume_drag",
    ".type flarecord_stream_volume_drag, @function",
    "flarecord_stream_volume_drag:",
    "mulss xmm0, dword ptr [rip + {limit}]",
    "call qword ptr [rip + {convert}]",
    "jmp qword ptr [rip + {drag}]",
    ".size flarecord_stream_volume_drag, . - flarecord_stream_volume_drag",
    ".hidden flarecord_stream_volume_track_old",
    ".type flarecord_stream_volume_track_old, @function",
    "flarecord_stream_volume_track_old:",
    "divss xmm0, dword ptr [rip + {limit}]",
    "movss dword ptr [rsp + 8], xmm0",
    "jmp qword ptr [rip + {track}]",
    ".size flarecord_stream_volume_track_old, . - flarecord_stream_volume_track_old",
    ".hidden flarecord_stream_volume_track_new",
    ".type flarecord_stream_volume_track_new, @function",
    "flarecord_stream_volume_track_new:",
    "divss xmm0, dword ptr [rip + {limit}]",
    "movss dword ptr [rsp + 0x24], xmm0",
    "jmp qword ptr [rip + {track}]",
    ".size flarecord_stream_volume_track_new, . - flarecord_stream_volume_track_new",
    limit = sym LIMIT,
    convert = sym FROM_PERCENT,
    drag = sym DRAG_RESUME,
    track = sym TRACK_RESUME,
);
unsafe extern "C" {
    fn flarecord_stream_volume_drag();
    fn flarecord_stream_volume_track_old();
    fn flarecord_stream_volume_track_new();
}

// Only the user/stream menu's Slider<closure> constructor is redirected, not
// the general Mana slider used by audio settings or NotificationVolume.
unsafe extern "C-unwind" fn slider(
    out: *mut c_void,
    capture: *mut c_void,
    entity: *const u32,
) -> *mut c_void {
    unsafe {
        resize(entity, None);
        (NATIVE.get().expect("installed volume sliders").slider)(out, capture, entity)
    }
}

unsafe extern "C-unwind" fn create(
    out: *mut c_void,
    app: *mut c_void,
    value: *const f32,
) -> *mut c_void {
    APP.set(app);
    unsafe {
        let result = (NATIVE.get().expect("installed volume sliders").create)(out, app, value);
        // The host initializer clamps to 200 before returning the entity.
        // Restore its saved value within the extended range on first creation.
        resize(out.cast(), Some(value.read()));
        result
    }
}

unsafe fn resize(entity: *const u32, initial: Option<f32>) {
    let app = APP.get();
    if app.is_null() {
        return;
    }
    unsafe {
        let native = NATIVE.get().expect("installed volume sliders");
        let state = (native.get)(app.byte_add(0x28), entity.read(), entity.add(1).read()).data;
        if state.addr() <= 1 || (&raw const (*state).tag).read() != 0 {
            return;
        }
        let maximum = limit();
        (&raw mut (*state).max).write(maximum);
        let value = initial.unwrap_or_else(|| (&raw const (*state).value).read());
        if value.is_finite() {
            (&raw mut (*state).value).write(value.clamp(0.0, maximum));
        }
    }
}

unsafe extern "C-unwind" fn convert(amplitude: f32) -> f32 {
    let original =
        unsafe { (NATIVE.get().expect("installed volume converter").convert)(amplitude) };
    let maximum = limit();
    if maximum > 200.0 && original >= 200.0 && amplitude.is_finite() {
        extended_percent(amplitude, maximum)
    } else {
        original
    }
}

pub(super) fn install(base: usize, build: NativeBuild) -> io::Result<()> {
    let (slots, targets, get, drag, track, from, track_hook) = match build {
        NativeBuild::V101321 => (
            [0x18a085a8, 0x18a0a7b8, 0x18900b50],
            [0xe2b638d, 0x1073b828, 0x11d1629e],
            0x140dd610,
            0xe4f4686,
            0xe4f487e,
            0x11d1630b,
            flarecord_stream_volume_track_old as *const () as usize,
        ),
        NativeBuild::V101652 => (
            [0x19e91220, 0x19e92978, 0x19daca18],
            [0xe46af6c, 0x11350cde, 0x12be3bb2],
            0x15092520,
            0xe6feefa,
            0xe6ff159,
            0x12be3c22,
            flarecord_stream_volume_track_new as *const () as usize,
        ),
        NativeBuild::Unknown => return Err(io::Error::other("unverified Phoenix volume controls")),
    };
    let old = build == NativeBuild::V101321;
    let constant = base + build.offset(0x190fe80, 0x17dd250);
    // Whole instructions: multiply percent + call converter; divide percent
    // + save normalized track value. Both shims preserve registers and flags.
    let mut drag_bytes = [0xf3, 0x0f, 0x59, 0x05, 0, 0, 0, 0, 0xff, 0x15, 0, 0, 0, 0];
    drag_bytes[4..8]
        .copy_from_slice(&((constant as isize - (base + drag + 8) as isize) as i32).to_le_bytes());
    let from_slot = base + build.offset(0x18900b60, 0x19daca28);
    drag_bytes[10..14].copy_from_slice(
        &((from_slot as isize - (base + drag + 14) as isize) as i32).to_le_bytes(),
    );
    let mut track_bytes = [
        0xf3,
        0x0f,
        0x5e,
        0x05,
        0,
        0,
        0,
        0,
        0xf3,
        0x0f,
        0x11,
        0x44,
        0x24,
        if old { 8 } else { 0x24 },
    ];
    track_bytes[4..8]
        .copy_from_slice(&((constant as isize - (base + track + 8) as isize) as i32).to_le_bytes());
    let hooks = [
        create as *const () as usize,
        slider as *const () as usize,
        convert as *const () as usize,
    ];
    let mut changes = Vec::new();
    unsafe {
        for ((slot, target), hook) in slots.into_iter().zip(targets).zip(hooks) {
            let expected = (base + target).to_le_bytes().to_vec();
            changes.push(Change {
                address: base + slot,
                before: expected,
                after: hook.to_le_bytes().to_vec(),
                executable: false,
            });
        }
        if ptr::with_exposed_provenance::<usize>(from_slot).read() != base + from {
            return Err(io::Error::other(
                "unexpected Phoenix volume conversion target",
            ));
        }
        for (offset, before, hook) in [
            (
                drag,
                drag_bytes,
                flarecord_stream_volume_drag as *const () as usize,
            ),
            (track, track_bytes, track_hook),
        ] {
            let mut jump = vec![0xff, 0x25, 0, 0, 0, 0];
            jump.extend_from_slice(&hook.to_le_bytes());
            changes.push(Change {
                address: base + offset,
                before: before.to_vec(),
                after: jump,
                executable: true,
            });
        }
        // Validate the entire profile before making any native writes.
        for change in &changes {
            if std::slice::from_raw_parts(
                ptr::with_exposed_provenance::<u8>(change.address),
                change.before.len(),
            ) != change.before
            {
                return Err(io::Error::other("unexpected Phoenix volume control layout"));
            }
        }
        NATIVE.get_or_init(|| Native {
            create: transmute::<usize, Create>(base + targets[0]),
            slider: transmute::<usize, Slider>(base + targets[1]),
            convert: transmute::<usize, Convert>(base + targets[2]),
            get: transmute::<usize, Get>(base + get),
        });
        FROM_PERCENT.store(base + from, std::sync::atomic::Ordering::Relaxed);
        DRAG_RESUME.store(base + drag + 14, std::sync::atomic::Ordering::Relaxed);
        TRACK_RESUME.store(base + track + 14, std::sync::atomic::Ordering::Relaxed);
        for (index, change) in changes.iter().enumerate() {
            if let Err(error) = change.write(&change.after) {
                for previous in changes[..index].iter().rev() {
                    if previous.write(&previous.before).is_err() {
                        eprintln!("Flarecord: could not restore volume control hooks");
                        std::process::exit(1);
                    }
                }
                return Err(error);
            }
        }
    }
    Ok(())
}

struct Change {
    address: usize,
    before: Vec<u8>,
    after: Vec<u8>,
    executable: bool,
}

impl Change {
    // Installation runs in the loader constructor, before GPUI/audio workers.
    // Text is never writable and executable at the same time.
    unsafe fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let page_size = unsafe { getpagesize() } as usize;
        let start = self.address / page_size * page_size;
        let end = (self.address + bytes.len()).div_ceil(page_size) * page_size;
        let page = ptr::with_exposed_provenance_mut(start);
        let address = ptr::with_exposed_provenance_mut::<u8>(self.address);
        let protection = PROT_READ | if self.executable { PROT_EXEC } else { 0 };
        unsafe {
            if mprotect(page, end - start, PROT_READ | PROT_WRITE) != 0 {
                return Err(io::Error::last_os_error());
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), address, bytes.len());
            if mprotect(page, end - start, protection) != 0 {
                let error = io::Error::last_os_error();
                ptr::copy_nonoverlapping(self.before.as_ptr(), address, self.before.len());
                if mprotect(page, end - start, protection) != 0 {
                    eprintln!("Flarecord: could not restore volume control permissions");
                    std::process::exit(1);
                }
                return Err(error);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::offset_of;
    use std::sync::atomic::Ordering;

    #[test]
    fn cached_slider_keeps_its_identity_and_tracks_live_limits() {
        unsafe extern "C-unwind" fn unused(
            out: *mut c_void,
            _: *mut c_void,
            _: *const f32,
        ) -> *mut c_void {
            out
        }
        unsafe extern "C-unwind" fn unused_slider(
            out: *mut c_void,
            _: *mut c_void,
            _: *const u32,
        ) -> *mut c_void {
            out
        }
        unsafe extern "C-unwind" fn identity(value: f32) -> f32 {
            value
        }
        unsafe extern "C-unwind" fn get(
            app: *mut c_void,
            generation: u32,
            index: u32,
        ) -> EntityValue {
            assert_eq!((generation, index), (7, 12));
            EntityValue {
                data: app.cast(),
                vtable: ptr::null(),
            }
        }
        assert_eq!(size_of::<State>(), 24);
        assert_eq!(offset_of!(State, max), 16);
        NATIVE.get_or_init(|| Native {
            create: unused,
            slider: unused_slider,
            convert: identity,
            get,
        });
        #[repr(C)]
        struct AppFixture {
            prefix: [u8; 0x28],
            state: State,
        }
        let mut app = AppFixture {
            prefix: [0; 0x28],
            state: State {
                tag: 0,
                value: 200.0,
                range_end: 0.0,
                min: 0.0,
                max: 200.0,
                step: 1.0,
            },
        };
        APP.set(ptr::from_mut(&mut app).cast());
        let entity = [7, 12];
        LIMIT.store(400.0_f32.to_bits(), Ordering::Relaxed);
        unsafe {
            resize(entity.as_ptr(), Some(350.0));
        }
        assert_eq!((app.state.value, app.state.max), (350.0, 400.0));
        LIMIT.store(700.0_f32.to_bits(), Ordering::Relaxed);
        unsafe {
            resize(entity.as_ptr(), None);
        }
        assert_eq!((app.state.value, app.state.max), (350.0, 700.0));
        LIMIT.store(200.0_f32.to_bits(), Ordering::Relaxed);
        unsafe {
            resize(entity.as_ptr(), None);
        }
        assert_eq!((app.state.value, app.state.max), (200.0, 200.0));
        assert_eq!((app.state.min, app.state.step), (0.0, 1.0));
        app.state.tag = 1;
        LIMIT.store(400.0_f32.to_bits(), Ordering::Relaxed);
        unsafe {
            resize(entity.as_ptr(), None);
        }
        assert_eq!(app.state.max, 200.0);
        LIMIT.store(200.0_f32.to_bits(), Ordering::Relaxed);
        APP.set(ptr::null_mut());
    }
}
