use std::cell::{Cell, RefCell};
use std::ffi::{c_int, c_void};
use std::io;
use std::mem::{MaybeUninit, transmute};
use std::ptr;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{ENABLED, Gesture, OPTIONS_MASK, gesture};
use crate::client::NativeBuild;
use crate::settings::{CallbackTable, CatalogNative, MousePress};
use crate::{
    PROT_EXEC, PROT_READ, PROT_WRITE, RefreshWindows, getpagesize, mprotect, window_refresh,
};

type BytePtr = *mut u8;

#[repr(C)]
struct RenderResult {
    first: usize,
    second: usize,
}

type ReadAccount = unsafe extern "C-unwind" fn(usize) -> BytePtr;
type UpdateActivation = unsafe extern "C-unwind" fn(BytePtr, BytePtr);
type InputDispatch = unsafe extern "C-unwind" fn(BytePtr, BytePtr, BytePtr) -> RenderResult;
type RowRender = unsafe extern "C-unwind" fn(
    *mut c_void,
    BytePtr,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    usize,
    f32,
) -> *mut c_void;
type MenuBuilder = unsafe extern "C-unwind" fn(
    *mut MenuItems,
    BytePtr,
    usize,
    usize,
    usize,
    usize,
    usize,
    f32,
) -> *mut MenuItems;
type GrowFrameCallbacks = unsafe extern "C-unwind" fn(*mut usize);
type RequestFrame = unsafe extern "C-unwind" fn(*mut *mut u8);
type DropItem = unsafe extern "C-unwind" fn(BytePtr);
type Allocate = unsafe extern "C-unwind" fn(usize, usize) -> BytePtr;
type Deallocate = unsafe extern "C-unwind" fn(BytePtr, usize, usize);

#[repr(C)]
struct MenuItems {
    capacity: usize,
    data: BytePtr,
    len: usize,
}

impl Drop for MenuItems {
    fn drop(&mut self) {
        let native = NATIVE.get().expect("initialized message menu");
        unsafe {
            for index in 0..self.len {
                (native.drop_item)(self.data.add(index * native.item_size));
            }
            if self.capacity != 0 {
                (native.deallocate)(self.data, self.capacity * native.item_size, 8);
            }
        }
    }
}

type MenuClick = unsafe extern "C-unwind" fn(BytePtr, *const u8, BytePtr, *mut BytePtr);

#[repr(C)]
struct MenuCallback {
    drop: usize,
    size: usize,
    align: usize,
    once: usize,
    mutable: usize,
    call: MenuClick,
}

#[repr(C)]
struct FrameCallback {
    data: BytePtr,
    vtable: &'static FrameVtable,
}

#[repr(C)]
struct FrameVtable {
    drop: Option<unsafe extern "C-unwind" fn(BytePtr)>,
    size: usize,
    align: usize,
    call_once: unsafe extern "C-unwind" fn(BytePtr, BytePtr, BytePtr),
}

#[repr(C)]
struct FrameCallbacks {
    borrows: isize,
    capacity: usize,
    data: *mut FrameCallback,
    len: usize,
}

struct Native {
    ui: CatalogNative,
    input: InputDispatch,
    activation: UpdateActivation,
    refresh_windows: RefreshWindows,
    row: RowRender,
    menu: MenuBuilder,
    row_id: usize,
    row_message: usize,
    account: ReadAccount,
    item_size: usize,
    grow_frames: GrowFrameCallbacks,
    request_frame: RequestFrame,
    drop_item: DropItem,
    allocate: Allocate,
    deallocate: Deallocate,
}

struct Pending {
    window_id: u64,
    message: u64,
    gesture: Gesture,
    started: Instant,
    items: Option<MenuItems>,
}

static NATIVE: OnceLock<Native> = OnceLock::new();
static ROW_PRESS: CallbackTable<MousePress> =
    CallbackTable::with_capture(row_press, size_of::<[u64; 2]>());
static NEXT_FRAME: FrameVtable = FrameVtable {
    drop: None,
    size: 0,
    align: 1,
    call_once: next_frame,
};

thread_local! {
    // Window IDs include a generation, so closing a window can't transfer a
    // held key or a pending click to a window reusing its slot.
    static BACKSPACE: Cell<Option<u64>> = const { Cell::new(None) };
    static LEFT_PRESS_WINDOW: Cell<Option<u64>> = const { Cell::new(None) };
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
}

const WINDOW_ID: usize = 0x37a0;
const WINDOW_MODIFIERS: usize = 0x415e;
const KEY_DOWN: u32 = 7;
const KEY_UP: u32 = 8;
const MOUSE_DOWN: u32 = 10;
const WINDOW_ACTIVE: usize = 0x4164;
const APP_PROPAGATE_EVENT: usize = 0x5e8;
const MOUSE_PAYLOAD: usize = 8;
const CLICK_COUNT: usize = 8;
const BUTTON: usize = 0x10;
const MOUSE_EVENT_SIZE: usize = 0x18;
const LEFT_BUTTON: u8 = 2;
const RIGHT_BUTTON: u8 = 3;
const TIMEOUT: Duration = Duration::from_millis(500);

pub(super) unsafe fn refresh(app: *mut c_void) {
    let native = NATIVE.get().expect("installed message rows");
    unsafe { (native.refresh_windows)(app) };
}

pub(super) fn installed() -> bool {
    NATIVE.get().is_some()
}

pub(super) fn install(base: usize, build: NativeBuild) -> io::Result<()> {
    if build == NativeBuild::Unknown {
        return Err(io::Error::other("unverified Phoenix message rows"));
    }
    let address = |old, new| base + build.offset(old, new);
    let refresh_windows = window_refresh(base, build)?;
    let input = address(0x14166810, 0x1511b890);
    let row = address(0xfa90d1f, 0xfb1886b);
    let menu = address(0xf8817f8, 0xf90dfe8);
    let activation = address(0x1416d2a0, 0x151223f0);
    let input_slot = address(0x1897d4e8, 0x19e1a770);
    let account = address(0x1071c15f, 0x11257d91);
    let account_slot = address(0x18963630, 0x19e04fc0);
    // The row and menu entry points start with the same sequence of complete instructions.
    // It only adjusts the stack and saves registers.
    let prologue = [
        0x55, 0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x53, 0x48, 0x81, 0xec, 0x00, 0x10,
        0x00, 0x00,
    ];
    let mut activation_prologue = prologue;
    activation_prologue[13..].copy_from_slice(&0xe8u32.to_le_bytes());
    unsafe {
        if read::<usize>(input_slot as BytePtr, 0) != input
            || read::<usize>(account_slot as BytePtr, 0) != account
            || read::<[u8; 17]>(row as BytePtr, 0) != prologue
            || read::<[u8; 17]>(menu as BytePtr, 0) != prologue
            || read::<[u8; 17]>(activation as BytePtr, 0) != activation_prologue
        {
            return Err(io::Error::other("unexpected Phoenix message click targets"));
        }
        let originals = [
            Trampoline::new(row, &prologue)?,
            Trampoline::new(menu, &prologue)?,
            Trampoline::new(activation, &activation_prologue)?,
        ];
        let entries = [
            (row, prologue, entry_jump(row_render as *const () as usize)),
            (
                menu,
                prologue,
                entry_jump(menu_builder as *const () as usize),
            ),
            (
                activation,
                activation_prologue,
                entry_jump(update_activation as *const () as usize),
            ),
        ];
        let rollback = |entries: &[(usize, [u8; 17], [u8; 17])]| {
            for (address, original, jump) in entries.iter().rev() {
                // These entry points refer to the allocated trampolines until restored.
                if patch(*address, jump, original, PROT_READ | PROT_EXEC).is_err() {
                    std::process::exit(1);
                }
            }
        };
        for (index, (address, original, jump)) in entries.iter().enumerate() {
            if let Err(error) = patch(*address, original, jump, PROT_READ | PROT_EXEC) {
                rollback(&entries[..index]);
                return Err(error);
            }
        }
        let input_jump = (input_dispatch as *const () as usize).to_ne_bytes();
        if let Err(error) = patch(input_slot, &input.to_ne_bytes(), &input_jump, PROT_READ) {
            rollback(&entries);
            return Err(error);
        }
        // The constructor runs before Phoenix dispatches input or renders rows.
        NATIVE.get_or_init(|| Native {
            ui: CatalogNative::new(base, build, None),
            input: transmute::<usize, InputDispatch>(input),
            refresh_windows,
            activation: transmute::<usize, UpdateActivation>(originals[2].0.addr()),
            row: transmute::<usize, RowRender>(originals[0].0.addr()),
            menu: transmute::<usize, MenuBuilder>(originals[1].0.addr()),
            row_id: build.offset(0x7d0, 0x7e0),
            row_message: build.offset(0x7b8, 0x7c8),
            account: transmute::<usize, ReadAccount>(account),
            item_size: build.offset(0x210, 0x218),
            grow_frames: transmute::<usize, GrowFrameCallbacks>(address(0xf0c82f0, 0xa708780)),
            request_frame: transmute::<usize, RequestFrame>(address(0x1410fd30, 0x150c4ff0)),
            drop_item: transmute::<usize, DropItem>(address(0xf4fcf2e, 0xf547ce5)),
            allocate: transmute::<usize, Allocate>(address(0xf2f8662, 0xff6ea27)),
            deallocate: transmute::<usize, Deallocate>(address(0xf2f86a7, 0xff6ea83)),
        });
        // The originals are called for the lifetime of the loaded library.
        std::mem::forget(originals);
    }
    Ok(())
}

unsafe fn read<T: Copy>(pointer: *const u8, offset: usize) -> T {
    unsafe { pointer.add(offset).cast::<T>().read_unaligned() }
}

unsafe extern "C-unwind" fn update_activation(window: BytePtr, app: BytePtr) {
    let native = NATIVE.get().expect("installed GPUI activation handler");
    unsafe {
        (native.activation)(window, app);
        if read::<u8>(window, WINDOW_ACTIVE) == 0 {
            let id = read::<u64>(window, WINDOW_ID);
            if BACKSPACE.get() == Some(id) {
                BACKSPACE.set(None);
            }
            PENDING.with_borrow_mut(|pending| {
                if pending
                    .as_ref()
                    .is_some_and(|pending| pending.window_id == id)
                {
                    *pending = None;
                }
            });
        }
    }
}

unsafe extern "C-unwind" fn input_dispatch(
    window: BytePtr,
    event: BytePtr,
    app: BytePtr,
) -> RenderResult {
    let native = NATIVE.get().expect("installed GPUI input slot");
    unsafe {
        let event_type = read::<u32>(event, 0);
        let window_id = read::<u64>(window, WINDOW_ID);
        if event_type == KEY_DOWN || event_type == KEY_UP {
            // Both keyboard variants store the owned Keystroke at +8.
            let key = read::<*const [u8; 9]>(event, 16);
            if read::<usize>(event, 24) == 9 && key.read() == *b"backspace" {
                BACKSPACE.set((event_type == KEY_DOWN).then_some(window_id));
            }
        }
        if event_type == MOUSE_DOWN {
            PENDING.with_borrow_mut(|pending| *pending = None);
        }
        if BACKSPACE.get().is_some_and(|held| held != window_id) {
            BACKSPACE.set(None);
        }
        if event_type != MOUSE_DOWN || read::<u8>(event, MOUSE_PAYLOAD + BUTTON) != LEFT_BUTTON {
            return (native.input)(window, event, app);
        }

        let mut right_press = [MaybeUninit::<usize>::uninit();
            (MOUSE_PAYLOAD + MOUSE_EVENT_SIZE) / size_of::<usize>()];
        let right = right_press.as_mut_ptr().cast::<u8>();
        // MouseDown owns only the inline payload. Its padding can be uninitialized.
        ptr::copy_nonoverlapping(event, right, MOUSE_PAYLOAD + MOUSE_EVENT_SIZE);
        let previous_window = LEFT_PRESS_WINDOW.replace(Some(window_id));
        let result = (native.input)(window, event, app);
        LEFT_PRESS_WINDOW.set(previous_window);
        if !PENDING.with_borrow(|pending| {
            pending
                .as_ref()
                .is_some_and(|press| press.window_id == window_id)
        }) {
            return result;
        }
        if !enqueue_frame(native, window) {
            PENDING.with_borrow_mut(|pending| *pending = None);
            return result;
        }
        // Some host menu listeners run in capture, before the message row's
        // listener. Dispatch the right press from the start so they see it.
        right
            .add(MOUSE_PAYLOAD + CLICK_COUNT)
            .cast::<usize>()
            .write(1);
        right.add(MOUSE_PAYLOAD + BUTTON).write(RIGHT_BUTTON);
        (native.input)(window, right, app)
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C-unwind" fn row_render(
    output: *mut c_void,
    row: BytePtr,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
    a7: usize,
    a8: usize,
    a9: usize,
    a10: usize,
    scale: f32,
) -> *mut c_void {
    let native = NATIVE.get().expect("installed message row");
    unsafe {
        let options = OPTIONS_MASK.load(Ordering::Relaxed);
        let capture = if options & ENABLED != 0 {
            // The stock renderer uses the same account accessor and compares
            // the account's user ID with the author in the message's Arc.
            let account = (native.account)(a4);
            let message = read::<u64>(row, native.row_id);
            let data = read::<BytePtr>(row, native.row_message);
            let author = read::<BytePtr>(data, 0x1e0);
            let own = read::<u64>(account, 0x10) != 0
                && read::<u64>(account, 0x18) == read::<u64>(author, 0x38);
            (message != 0).then_some([message, u64::from(own)])
        } else {
            None
        };
        let result = (native.row)(output, row, a2, a3, a4, a5, a6, a7, a8, a9, a10, scale);
        if let Some(capture) = capture {
            native.ui.wrap_message_row(output, capture, &ROW_PRESS);
        }
        result
    }
}

unsafe fn row_press(
    capture: *const u64,
    event: *const c_void,
    phase: u8,
    hitbox: *const c_void,
    window: *mut c_void,
    app: *mut c_void,
) {
    let options = OPTIONS_MASK.load(Ordering::Relaxed);
    if options & ENABLED == 0 || phase != 1 {
        return;
    }
    let native = NATIVE.get().expect("installed message row");
    let window = window.cast::<u8>();
    let event = event.cast::<u8>();
    unsafe {
        if read::<u8>(event, BUTTON) != LEFT_BUTTON || !native.ui.hovered(hitbox, window.cast()) {
            return;
        }
        let [message, own] = capture.cast::<[u64; 2]>().read();
        let window_id = read(window, WINDOW_ID);
        if LEFT_PRESS_WINDOW.get() != Some(window_id) {
            return;
        }
        let ctrl = read::<u8>(window, WINDOW_MODIFIERS) != 0;
        let shift = read::<u8>(window, WINDOW_MODIFIERS + 2) != 0;
        let Some(gesture) = gesture(
            options,
            read(event, CLICK_COUNT),
            BACKSPACE.get() == Some(window_id),
            ctrl,
            shift,
            own != 0,
        ) else {
            return;
        };
        PENDING.with_borrow_mut(|pending| {
            *pending = Some(Pending {
                window_id,
                message,
                gesture,
                started: Instant::now(),
                items: None,
            });
        });
        app.cast::<u8>().add(APP_PROPAGATE_EVENT).write(0);
    }
}

unsafe fn enqueue_frame(native: &Native, window: BytePtr) -> bool {
    unsafe {
        // Window owns Rc<RefCell<Vec<_>>>. Skip the two Rc counts.
        let frames = read::<BytePtr>(window, 0x3850)
            .add(16)
            .cast::<FrameCallbacks>();
        if (*frames).borrows != 0 {
            return false;
        }
        (*frames).borrows = -1;
        if (*frames).len == (*frames).capacity {
            (native.grow_frames)(&raw mut (*frames).capacity);
        }
        (*frames).data.add((*frames).len).write(FrameCallback {
            data: ptr::dangling_mut(),
            vtable: &NEXT_FRAME,
        });
        (*frames).len += 1;
        (*frames).borrows = 0;
        // Request the host platform frame and fire Window's wake callback, as
        // its regular on-next-frame scheduler does.
        let platform = read::<BytePtr>(window, 0x37d0);
        let vtable = read::<BytePtr>(window, 0x37d8);
        let request = read::<unsafe extern "C-unwind" fn(BytePtr)>(vtable, 0x1e0);
        request(platform);
        (native.request_frame)(window.add(0x37c8).cast());
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe extern "C-unwind" fn menu_builder(
    output: *mut MenuItems,
    input: BytePtr,
    a2: usize,
    a3: usize,
    a4: usize,
    a5: usize,
    a6: usize,
    scale: f32,
) -> *mut MenuItems {
    let native = NATIVE.get().expect("installed message menu");
    unsafe {
        // The builder consumes its input. Only copy the message ID.
        let message = read::<u64>(input, 0x88);
        let result = (native.menu)(output, input, a2, a3, a4, a5, a6, scale);
        PENDING.with_borrow_mut(|pending| {
            if let Some(pending) = pending
                .as_mut()
                .filter(|pending| pending.message == message && pending.started.elapsed() < TIMEOUT)
            {
                let items = ptr::replace(
                    output,
                    MenuItems {
                        capacity: 0,
                        data: ptr::without_provenance_mut(8),
                        len: 0,
                    },
                );
                pending.items = Some(items);
            }
        });
        result
    }
}

unsafe extern "C-unwind" fn next_frame(_: BytePtr, window: BytePtr, app: BytePtr) {
    let native = NATIVE.get().expect("installed message menu");
    let Some(pending) = PENDING.with_borrow_mut(Option::take) else {
        return;
    };
    let options = OPTIONS_MASK.load(Ordering::Relaxed);
    unsafe {
        if options & ENABLED == 0
            || options & pending.gesture.option() == 0
            || pending.window_id != read::<u64>(window, WINDOW_ID)
            || pending.started.elapsed() >= TIMEOUT
        {
            return;
        }
        if let Some(items) = pending.items {
            // Close the native popover before opening the editor, reply bar,
            // or any dialog the host action needs.
            native.dismiss_menu(window, app);
            native.run(&items, pending.gesture, window, app);
        } else if enqueue_frame(native, window) {
            PENDING.with_borrow_mut(|current| *current = Some(pending));
        }
    }
}

impl Native {
    unsafe fn dismiss_menu(&self, window: BytePtr, app: BytePtr) {
        // GPUI owns and drops the PlatformInput and its key string. Match the
        // native synthetic keystroke layout, including Option<String>::None.
        let key = b"escape";
        let mut event = [0usize; 0x100 / size_of::<usize>()];
        unsafe {
            let data = (self.allocate)(key.len(), 1);
            if data.is_null() {
                return;
            }
            ptr::copy_nonoverlapping(key.as_ptr(), data, key.len());
            event[..5].copy_from_slice(&[
                KEY_DOWN as usize,
                key.len(),
                data.addr(),
                key.len(),
                1 << (usize::BITS - 1),
            ]);
            (self.input)(window, event.as_mut_ptr().cast(), app);
        }
    }

    unsafe fn find_item(&self, items: &MenuItems, id: &[u8]) -> Option<BytePtr> {
        unsafe {
            (0..items.len)
                .map(|index| items.data.add(index * self.item_size))
                .find(|&item| {
                    read::<u64>(item, 0) == 2
                        && read::<u64>(item, 8) == 0
                        && read::<u8>(item, 0xc8) as usize == id.len()
                        && std::slice::from_raw_parts(item.add(0xc9), id.len()) == id
                })
        }
    }

    unsafe fn run(&self, items: &MenuItems, gesture: Gesture, window: BytePtr, mut app: BytePtr) {
        unsafe {
            let item = self.find_item(
                items,
                match gesture {
                    Gesture::Delete => b"delete",
                    Gesture::Edit => b"edit",
                    Gesture::Reply { .. } => b"reply",
                },
            );
            let Some(item) = item else { return };
            let rc = read::<BytePtr>(item, 0x10);
            let table = read::<*const MenuCallback>(item, 0x18);
            if rc.is_null() || table.is_null() {
                return;
            }
            let align = (*table).align;
            let capture = rc.add(16usize.next_multiple_of(align));
            let shift = window.add(WINDOW_MODIFIERS + 2);
            let previous = shift.replace(u8::from(match gesture {
                Gesture::Delete => true, // Phoenix's Shift+Delete item skips confirmation.
                Gesture::Reply { suppress_mention } => suppress_mention,
                Gesture::Edit => false,
            }));
            ((*table).call)(capture, ptr::null(), window, &raw mut app);
            shift.write(previous);
        }
    }
}

struct Trampoline(BytePtr);

unsafe extern "C" {
    fn mmap(
        address: BytePtr,
        length: usize,
        protect: c_int,
        flags: c_int,
        fd: c_int,
        offset: i64,
    ) -> BytePtr;
    fn munmap(address: BytePtr, length: usize) -> c_int;
}

impl Trampoline {
    const SIZE: usize = 34;

    fn new(entry: usize, prologue: &[u8; 17]) -> io::Result<Self> {
        unsafe {
            const MAP_PRIVATE_ANONYMOUS: c_int = 0x22;
            let address = mmap(
                ptr::null_mut(),
                Self::SIZE,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE_ANONYMOUS,
                -1,
                0,
            );
            if address.addr() == usize::MAX {
                return Err(io::Error::last_os_error());
            }
            let memory = Self(address);
            address.cast::<[u8; 17]>().write(*prologue);
            address
                .add(prologue.len())
                .cast::<[u8; 17]>()
                .write(entry_jump(entry + prologue.len()));
            if mprotect(address.cast(), Self::SIZE, PROT_READ | PROT_EXEC) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(memory)
        }
    }
}

impl Drop for Trampoline {
    fn drop(&mut self) {
        unsafe { munmap(self.0, Self::SIZE) };
    }
}

fn entry_jump(target: usize) -> [u8; 17] {
    // RIP-relative indirect jump preserves the native argument registers.
    let mut jump = [
        0xff, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x90, 0x90, 0x90,
    ];
    jump[6..14].copy_from_slice(&target.to_ne_bytes());
    jump
}

unsafe fn patch<const N: usize>(
    address: usize,
    original: &[u8; N],
    replacement: &[u8; N],
    protection: c_int,
) -> io::Result<()> {
    unsafe {
        let page_size = getpagesize() as usize;
        let start = address / page_size * page_size;
        let length = (address + N - start).next_multiple_of(page_size);
        let pages = ptr::with_exposed_provenance_mut(start);
        let target = ptr::with_exposed_provenance_mut::<[u8; N]>(address);
        if mprotect(pages, length, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        target.write(*replacement);
        if mprotect(pages, length, protection) != 0 {
            let error = io::Error::last_os_error();
            target.write(*original);
            if mprotect(pages, length, protection) != 0 {
                std::process::exit(1);
            }
            return Err(error);
        }
        Ok(())
    }
}
