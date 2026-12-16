use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::io;
use std::mem::{MaybeUninit, transmute};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::{Call, duration};
use crate::client::NativeBuild;
use crate::{
    PROT_EXEC, PROT_READ, PROT_WRITE, RefreshWindows, getpagesize, mprotect, window_refresh,
};

mod patch;

type Raw = *mut c_void;
type RenderPanel = unsafe extern "C-unwind" fn(Raw, Raw, Raw, Raw) -> Raw;
type Dispatch = unsafe extern "C-unwind" fn(Raw, Raw, u64, u32, Raw) -> Raw;
type ReadStatus = unsafe extern "C-unwind" fn(*mut Status, Raw, u8, u8) -> *mut Status;
type UpdateApp = unsafe extern "C-unwind" fn(Raw);
type DropStrong = unsafe extern "C-unwind" fn(*const Raw);
type AddChild = unsafe extern "C-unwind" fn(Raw, Raw) -> Raw;
type MakeText = unsafe extern "C-unwind" fn(*mut SharedText, *const u8, usize) -> *mut SharedText;
type StatusText =
    unsafe extern "C-unwind" fn(*const *const u32, *const u8, usize, *mut SharedText) -> Raw;
type TextStyle = unsafe extern "C-unwind" fn(*mut Raw) -> *mut u8;

#[repr(C, align(8))]
struct SharedText([MaybeUninit<u8>; 24]);

// Phoenix owns the localized string. The RTC selector reads its indicator
// and connection kind separately.
#[repr(C, align(8))]
struct Status {
    text: SharedText,
    _indicator: MaybeUninit<u8>,
    kind: u8,
}

#[repr(C, align(8))]
struct SelectedChannel {
    channel_present: u64,
    channel: MaybeUninit<u64>,
}

#[derive(Clone, Copy)]
struct Slot(usize, usize);

struct Profile {
    panel: (usize, usize),
    status: Slot,
    status_call: usize,
    channel_stack: u32,
    dispatch: Slot,
    finish_update: Slot,
    post_update: usize,
    drop_strong: Slot,
    make_text: Slot,
    status_text: usize,
    text_style: Slot,
    add_child: Slot,
    name_child: usize,
}

impl Profile {
    fn select(build: NativeBuild) -> Option<Self> {
        Some(match build {
            NativeBuild::V101321 => Self {
                panel: (0xe69e90d, 0xe4e6b35),
                status: Slot(0x18a10798, 0x11d17c30),
                status_call: 0xe4e6d75,
                channel_stack: 0xa0,
                dispatch: Slot(0x18b30a40, 0x1218c5e0),
                finish_update: Slot(0x188ee4c8, 0x141284e0),
                post_update: 0x141961a0,
                drop_strong: Slot(0x188ee200, 0x140f0290),
                make_text: Slot(0x188ee3f8, 0x141ef195),
                status_text: 0x104bdc08,
                text_style: Slot(0x18aa96e8, 0xb0b4aa2),
                add_child: Slot(0x18aa8fc0, 0x104a7a11),
                name_child: 0x104c70ac,
            },
            NativeBuild::V101652 => Self {
                panel: (0xe8dc4da, 0xe6ef4b9),
                status: Slot(0x19e97a40, 0x12be5949),
                status_call: 0xe6ef748,
                channel_stack: 0xb0,
                dispatch: Slot(0x19f976c8, 0x130d1c30),
                finish_update: Slot(0x19d9cf18, 0x150dd7a0),
                post_update: 0x1514b2f0,
                drop_strong: Slot(0x19d9dfc0, 0x150a5600),
                make_text: Slot(0x19d9c548, 0x151a48d6),
                status_text: 0x10cee010,
                text_style: Slot(0x19f1c848, 0xabc2655),
                add_child: Slot(0x19f1c648, 0x10cbc303),
                name_child: 0x10d0821a,
            },
            NativeBuild::Unknown => return None,
        })
    }
}

struct Native {
    panel: RenderPanel,
    status: ReadStatus,
    dispatch: Dispatch,
    refresh_windows: RefreshWindows,
    finish_update: UpdateApp,
    post_update: UpdateApp,
    drop_strong: DropStrong,
    make_text: MakeText,
    status_text: StatusText,
    text_style: TextStyle,
    add_child: AddChild,
}

#[derive(Default)]
struct UiState {
    // One weak count keeps the AppCell header available after the App drops.
    app_cell: Option<Raw>,
    call: Call,
    observed_status: bool,
    connected: bool,
    next_tick: Option<Instant>,
    updater_tick: Option<Instant>,
}

thread_local! {
    static UI: RefCell<UiState> = RefCell::default();
}

static NATIVE: OnceLock<Native> = OnceLock::new();
static ENABLED: AtomicBool = AtomicBool::new(false);
const APP_THIS: usize = 0x2f8;
const APP_VALUE: usize = 0x80;
const APP_BORROW: usize = 0x78;
const APP_QUITTING: usize = 0x66b;
const APP_UPDATE_DEPTH: usize = 0x5e0;

pub(super) fn supported(build: NativeBuild) -> bool {
    Profile::select(build).is_some()
}

pub(super) fn installed() -> bool {
    NATIVE.get().is_some()
}

pub(super) unsafe fn update(app: Raw, enabled: bool) {
    if ENABLED.swap(enabled, Ordering::Relaxed) != enabled {
        UI.with_borrow_mut(|state| state.next_tick = None);
        let native = NATIVE.get().expect("installed CallTimer");
        unsafe { (native.refresh_windows)(app) };
    }
}

pub(super) fn install(base: usize, build: NativeBuild, enabled: bool) -> io::Result<()> {
    let profile =
        Profile::select(build).ok_or_else(|| io::Error::other("unverified voice panel"))?;
    let address = |offset| base + offset;

    unsafe {
        let refresh_windows = window_refresh(base, build)?;
        let native = Native {
            panel: transmute::<usize, RenderPanel>(address(profile.panel.1)),
            status: transmute::<usize, ReadStatus>(profile.status.check(base)?),
            dispatch: transmute::<usize, Dispatch>(profile.dispatch.check(base)?),
            refresh_windows,
            finish_update: transmute::<usize, UpdateApp>(profile.finish_update.check(base)?),
            post_update: transmute::<usize, UpdateApp>(address(profile.post_update)),
            drop_strong: transmute::<usize, DropStrong>(profile.drop_strong.check(base)?),
            make_text: transmute::<usize, MakeText>(profile.make_text.check(base)?),
            status_text: transmute::<usize, StatusText>(address(profile.status_text)),
            text_style: transmute::<usize, TextStyle>(profile.text_style.check(base)?),
            add_child: transmute::<usize, AddChild>(profile.add_child.check(base)?),
        };
        let thunks = patch::Thunks::new(
            base,
            [
                render_panel as *const () as usize,
                read_status as *const () as usize,
                add_timer as *const () as usize,
            ],
            profile.channel_stack,
        )?;
        let [panel, status, child] = thunks.addresses();
        let patches = [
            patch::Patch::direct(address(profile.panel.0), address(profile.panel.1), panel)?,
            patch::Patch::indirect(
                address(profile.status_call),
                address(profile.status.0),
                status,
            )?,
            patch::Patch::indirect(
                address(profile.name_child),
                address(profile.add_child.0),
                child,
            )?,
            patch::Patch::slot(base, profile.dispatch, dispatch as *const () as usize)?,
        ];
        patch::install(&patches)?;
        ENABLED.store(enabled, Ordering::Relaxed);
        NATIVE.get_or_init(|| native);
        std::mem::forget(thunks);
    }
    Ok(())
}

unsafe extern "C-unwind" fn render_panel(out: Raw, view: Raw, window: Raw, app: Raw) -> Raw {
    let native = NATIVE.get().expect("installed CallTimer");
    UI.with_borrow_mut(|state| state.observed_status = false);
    unsafe {
        remember_app(app);
        let result = (native.panel)(out, view, window, app);
        UI.with_borrow_mut(|state| {
            // The voice panel skips its status selector when the call has
            // ended and there is no connection status to render.
            if !state.observed_status {
                state.call = Call::default();
                state.connected = false;
                state.next_tick = None;
            }
        });
        result
    }
}

unsafe fn remember_app(app: Raw) {
    UI.with_borrow_mut(|state| unsafe {
        if state.app_cell.is_some() || app.is_null() {
            return;
        }
        let cell = app.byte_add(APP_THIS).cast::<Raw>().read();
        if cell.is_null()
            || cell.wrapping_byte_add(APP_VALUE) != app
            || cell.cast::<usize>().read() == 0
        {
            return;
        }
        let weak = cell.cast::<usize>().add(1);
        if let Some(count) = weak.read().checked_add(1) {
            weak.write(count);
            state.app_cell = Some(cell);
        }
    });
}

unsafe extern "C-unwind" fn read_status(
    output: *mut Status,
    store: Raw,
    flag: u8,
    video: u8,
    selected: *const SelectedChannel,
) -> *mut Status {
    let native = NATIVE.get().expect("installed CallTimer");
    unsafe {
        // Read the channel that the voice panel selected, including its
        // override when Phoenix switches the displayed voice session.
        let channel = ((*selected).channel_present == 1).then(|| (*selected).channel.assume_init());
        let result = (native.status)(output, store, flag, video);
        let connected = matches!((*output).kind, 1 | 2);
        UI.with_borrow_mut(|state| {
            state.call.observe(channel, connected, Instant::now());
            state.observed_status = true;
            state.connected = connected;
            if !connected {
                state.next_tick = None;
            }
        });
        result
    }
}

unsafe extern "C-unwind" fn add_timer(parent: Raw, label: Raw) -> Raw {
    let native = NATIVE.get().expect("installed CallTimer");
    let now = Instant::now();
    let elapsed = UI.with_borrow_mut(|state| {
        if !ENABLED.load(Ordering::Relaxed) || !state.connected {
            return None;
        }
        let elapsed = state.call.elapsed(now)?;
        state.next_tick = state
            .call
            .started?
            .checked_add(Duration::from_secs(elapsed + 1));
        Some(elapsed)
    });
    // Phoenix has already made this parent a column. Keep the native status
    // row intact and add the timer after the channel or DM name.
    unsafe {
        let Some(elapsed) = elapsed else {
            return (native.add_child)(parent, label);
        };
        let text = duration(elapsed);
        let mut shared = MaybeUninit::<SharedText>::uninit();
        (native.make_text)(shared.as_mut_ptr(), text.as_ptr(), text.len());

        let id = b"flarecord-call-duration";
        let green = 0x23a5_5affu32;
        let color = &raw const green;
        let mut timer =
            (native.status_text)(&raw const color, id.as_ptr(), id.len(), shared.as_mut_ptr());
        // The checked style layout matches the catalog's native text styles.
        // Use 12px regular text with a 16px line, retaining the green foreground.
        let style = (native.text_style)(&raw mut timer);
        style.add(0x30).cast::<u32>().write_unaligned(1);
        style.add(0x34).cast::<f32>().write_unaligned(400.0);
        style
            .add(0x38)
            .cast::<u64>()
            .write_unaligned(u64::from(12.0_f32.to_bits()) << 32);
        style
            .add(0x58)
            .cast::<u64>()
            .write_unaligned(u64::from(16.0_f32.to_bits()) << 32);
        let parent = (native.add_child)(parent, label);
        (native.add_child)(parent, timer)
    }
}

unsafe extern "C-unwind" fn dispatch(
    out: Raw,
    data: Raw,
    seconds: u64,
    nanos: u32,
    context: Raw,
) -> Raw {
    let native = NATIVE.get().expect("installed CallTimer");
    let Some(tick) =
        UI.with_borrow(|state| state.next_tick.into_iter().chain(state.updater_tick).min())
    else {
        return unsafe { (native.dispatch)(out, data, seconds, nanos, context) };
    };
    let (seconds, nanos) = deadline_timeout(tick, Instant::now(), seconds, nanos);
    let result = unsafe { (native.dispatch)(out, data, seconds, nanos, context) };
    let due = UI.with_borrow_mut(|state| {
        let updater_due = state.updater_tick.is_some_and(|at| at <= Instant::now());
        if updater_due {
            // The next Settings layer render renews this deadline. Closing
            // Settings therefore stops UI polling while release checks continue.
            state.updater_tick = None;
        }
        if state.next_tick.is_some_and(|at| at <= Instant::now()) || updater_due {
            state.next_tick = None;
            state.app_cell
        } else {
            None
        }
    });
    if let Some(cell) = due {
        unsafe { refresh_after_dispatch(native, cell) };
    }
    result
}

fn deadline_timeout(tick: Instant, now: Instant, seconds: u64, nanos: u32) -> (u64, u32) {
    let wait = tick.saturating_duration_since(now);
    // The nanoseconds niche in Phoenix's Option<Duration> represents an
    // indefinite event-loop wait.
    let host = (nanos < 1_000_000_000).then(|| Duration::new(seconds, nanos));
    let wait = host.map_or(wait, |host| host.min(wait));
    (wait.as_secs(), wait.subsec_nanos())
}

struct AppGuard {
    cell: Raw,
    native: &'static Native,
}

impl Drop for AppGuard {
    fn drop(&mut self) {
        unsafe {
            self.cell.byte_add(APP_BORROW).cast::<isize>().write(0);
            let strong = self.cell.cast::<usize>();
            let count = strong.read() - 1;
            strong.write(count);
            if count == 0 {
                (self.native.drop_strong)(&raw const self.cell);
            }
        }
    }
}

unsafe fn refresh_after_dispatch(native: &'static Native, cell: Raw) {
    // This is the same thread that captured the App. Match its normal update
    // protocol and let its next frame rebuild the voice panel.
    unsafe {
        let strong = cell.cast::<usize>();
        let count = strong.read();
        let borrow = cell.byte_add(APP_BORROW).cast::<isize>();
        if count == 0 || count == usize::MAX {
            return;
        }
        if borrow.read() != 0 {
            UI.with_borrow_mut(|state| {
                state.next_tick = Some(Instant::now() + Duration::from_millis(16));
            });
            return;
        }
        if cell.byte_add(APP_QUITTING).cast::<u8>().read() != 0 {
            return;
        }
        let app = cell.byte_add(APP_VALUE);
        let depth = app.byte_add(APP_UPDATE_DEPTH).cast::<usize>();
        if depth.read() != 0 {
            return;
        }
        strong.write(count + 1);
        borrow.write(-1);
        let _app = AppGuard { cell, native };

        depth.write(1);
        crate::settings::refresh_updater(app);
        (native.refresh_windows)(app);
        (native.finish_update)(app);
        (native.post_update)(cell);
    }
}

impl Slot {
    unsafe fn check(self, base: usize) -> io::Result<usize> {
        let target = base + self.1;
        let slot = ptr::with_exposed_provenance::<usize>(base + self.0);
        if unsafe { slot.read() } != target {
            return Err(io::Error::other(format!(
                "unexpected Phoenix target at {:#x}",
                self.0
            )));
        }
        Ok(target)
    }
}

// Reuse the checked event-loop deadline and AppCell ownership for updater status.
pub(super) unsafe fn watch_updater(app: Raw, visible: bool) {
    if !installed() {
        return;
    }
    unsafe { remember_app(app) };
    UI.with_borrow_mut(|state| {
        if visible {
            state
                .updater_tick
                .get_or_insert_with(|| Instant::now() + Duration::from_secs(1));
        } else {
            state.updater_tick = None;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_the_host_wait_at_the_tick_deadline() {
        let now = Instant::now();
        let tick = now + Duration::from_millis(400);
        let no_timeout = 1_000_000_000;
        assert_eq!(deadline_timeout(tick, now, 0, no_timeout), (0, 400_000_000));
        assert_eq!(deadline_timeout(tick, now, 1, 0), (0, 400_000_000));
        assert_eq!(deadline_timeout(tick, now, 0, 20_000_000), (0, 20_000_000));
        assert_eq!(deadline_timeout(now, now, 1, 0), (0, 0));
    }
}
