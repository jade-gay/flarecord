use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::OnceLock;

use crate::client::NativeBuild;
use crate::{PROT_READ, PROT_WRITE, RefreshWindows, getpagesize, mprotect, window_refresh};

type Raw = *mut c_void;

#[repr(C, align(8))]
struct Element([MaybeUninit<u8>; 0x20]);

#[repr(C)]
struct Elements {
    capacity: usize,
    data: *mut Element,
    len: usize,
}

// The main-window overlay thunk accepts sret, workspace, provider, Window,
// and Context<Workspace>. Its tail call inserts scope 0xff on both builds.
type Render =
    unsafe extern "C-unwind" fn(*mut Elements, Raw, Raw, Raw, *const Context) -> *mut Elements;
type Grow = unsafe extern "C-unwind" fn(*mut Elements);
type Notify = unsafe extern "C-unwind" fn(Raw, u32, u32);

#[repr(C)]
struct Context {
    app: Raw,
    generation: u32,
    index: u32,
}

struct Native {
    render: Render,
    grow: Grow,
    notify: Notify,
    refresh_windows: RefreshWindows,
}

#[derive(Clone, Copy)]
struct View {
    window: Raw,
    app: Raw,
    generation: u32,
    index: u32,
}

static NATIVE: OnceLock<Native> = OnceLock::new();
thread_local! {
    static VIEW: Cell<Option<View>> = const { Cell::new(None) };
}

pub(super) fn owns_window(window: Raw) -> bool {
    VIEW.get().is_some_and(|view| view.window == window)
}

pub(super) fn install(base: usize, build: NativeBuild) -> io::Result<()> {
    let slot = base + build.offset(0x18a045d8, 0x19e8db10);
    let target = base + build.offset(0xfd02802, 0x102e79ab);
    let grow_slot = base + build.offset(0x188eeb30, 0x19d9d8f0);
    let grow_target = base + build.offset(0xf0c8350, 0xafa6590);
    let refresh_windows = window_refresh(base, build)?;
    // The grow slot is the Vec<AnyElement> specialization (32-byte elements,
    // 8-byte alignment), not the small-vector appender used for Div children.
    unsafe {
        if ptr::with_exposed_provenance::<usize>(slot).read() != target
            || ptr::with_exposed_provenance::<usize>(grow_slot).read() != grow_target
        {
            return Err(io::Error::other(
                "unexpected update log overlay or vector grow target",
            ));
        }
        NATIVE.get_or_init(|| Native {
            render: std::mem::transmute::<usize, Render>(target),
            grow: std::mem::transmute::<usize, Grow>(grow_target),
            notify: std::mem::transmute::<usize, Notify>(
                base + build.offset(0x14137970, 0x150ecc30),
            ),
            refresh_windows,
        });
        let page_size = getpagesize() as usize;
        let page = ptr::with_exposed_provenance_mut((slot / page_size) * page_size);
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        let slot = ptr::with_exposed_provenance_mut::<usize>(slot);
        slot.write(render as *const () as usize);
        if mprotect(page, page_size, PROT_READ) != 0 {
            let error = io::Error::last_os_error();
            slot.write(target);
            return Err(error);
        }
    }
    Ok(())
}

pub(super) fn refresh(app: Raw) {
    if let Some(native) = NATIVE.get()
        && let Some(view) = VIEW.get().filter(|view| view.app == app)
    {
        unsafe {
            (native.notify)(app, view.generation, view.index);
            (native.refresh_windows)(app);
        }
    }
}

unsafe extern "C-unwind" fn render(
    output: *mut Elements,
    workspace: Raw,
    provider: Raw,
    window: Raw,
    context: *const Context,
) -> *mut Elements {
    let native = NATIVE.get().expect("installed update log overlay");
    let result = unsafe { (native.render)(output, workspace, provider, window, context) };
    let context = unsafe { &*context };
    VIEW.set(Some(View {
        window,
        app: context.app,
        generation: context.generation,
        index: context.index,
    }));
    if super::visible(window) {
        let elements = unsafe { &mut *output };
        // Keep writes inside Phoenix's owned allocation and grow it with its
        // own allocator. No Rust Vec ever takes ownership of native elements.
        if elements.len > elements.capacity || elements.capacity > 65536 {
            return result;
        }
        if elements.len == elements.capacity {
            unsafe { (native.grow)(elements) };
        }
        if elements.len < elements.capacity && !elements.data.is_null() {
            let mut element = MaybeUninit::<Element>::uninit();
            crate::settings::render_changelog(
                element.as_mut_ptr().cast(),
                window,
                context.app,
                false,
            );
            unsafe { elements.data.add(elements.len).write(element.assume_init()) };
            elements.len += 1;
        }
    }
    result
}
