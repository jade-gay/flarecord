use std::cell::Cell;
use std::ffi::c_void;
use std::io;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::OnceLock;

use super::{Tab, catalog};
use crate::client::NativeBuild;
use crate::{PROT_READ, PROT_WRITE, getpagesize, mprotect};

// Phoenix reserves this normally hidden page in both verified layouts.
const CARRIER_PAGE: u8 = 25;

#[repr(C)]
struct Context {
    app: *mut c_void,
    entity: Entity,
}

#[repr(C)]
struct Entity {
    generation: u32,
    index: u32,
    tail: [MaybeUninit<usize>; 3],
}

#[repr(C)]
struct SidebarInput {
    _provider: *mut c_void,
    window: *mut c_void,
}

#[repr(C)]
struct SidebarCapture {
    input: *const SidebarInput,
    entity: *const Entity,
}

#[repr(C)]
struct SectionArgs {
    host: *mut c_void,
    _provider: *mut c_void,
    _vtable: *const c_void,
    window: *mut c_void,
    context: *mut Context,
}

type Render = unsafe extern "C-unwind" fn(*mut c_void, u32, *const SectionArgs) -> *mut c_void;
type RenderLayer = unsafe extern "C-unwind" fn(
    *mut c_void,
    *mut c_void,
    *mut c_void,
    *const Context,
) -> *mut c_void;
type SidebarUpdate =
    unsafe extern "C-unwind" fn(*mut SidebarCapture, *mut c_void, *const c_void, *mut c_void);
type CloneEntity = unsafe extern "C-unwind" fn(*mut Entity, *const Entity) -> *mut Entity;
type DropEntityWeak = unsafe extern "C-unwind" fn(*mut MaybeUninit<usize>);
type SetPage = unsafe extern "C-unwind" fn(*mut c_void, u8, *mut Context);
type Notify = unsafe extern "C-unwind" fn(*mut c_void, u32, u32);
type RenderCatalog = fn(*mut c_void, Tab) -> *mut c_void;

struct Page {
    render: Render,
    render_layer: RenderLayer,
    sidebar_update: SidebarUpdate,
    clone_entity: CloneEntity,
    drop_entity_weak: DropEntityWeak,
    set_page: SetPage,
    notify: Notify,
    render_catalog: RenderCatalog,
    current_page: usize,
}

static PAGE: OnceLock<Page> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq)]
struct View {
    window: *mut c_void,
    app: *mut c_void,
    generation: u32,
    index: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Selection {
    view: View,
    tab: Tab,
}

thread_local! {
    static VIEW: Cell<Option<View>> = const { Cell::new(None) };
    static LAYER: Cell<Option<View>> = const { Cell::new(None) };
    static PENDING: Cell<Option<Selection>> = const { Cell::new(None) };
    static SELECTION: Cell<Option<Selection>> = const { Cell::new(None) };
}

fn slots(base: usize, build: NativeBuild) -> [(usize, usize); 4] {
    [
        (
            build.offset(0x188f4640, 0x19da1f80),
            build.offset(0xab7f578, 0xa5f56f1),
        ),
        (
            build.offset(0x18a847f0, 0x19efbd18),
            build.offset(0xfdd7051, 0x103e03ce),
        ),
        (
            build.offset(0x17f37608, 0x193f0a78),
            build.offset(0xac55ac9, 0xa6d9ae3),
        ),
        (
            build.offset(0x17f37610, 0x193f0a80),
            build.offset(0xac175cb, 0xa691de6),
        ),
    ]
    .map(|(slot, target)| (base + slot, base + target))
}

pub(super) fn prepare(base: usize, build: NativeBuild) -> io::Result<()> {
    let slots = slots(base, build);
    for (address, original) in slots {
        let slot = ptr::with_exposed_provenance::<usize>(address);
        if unsafe { slot.read() } != original {
            return Err(io::Error::other(
                "unexpected settings navigation call target",
            ));
        }
    }
    // Each address and signature belongs to the build checked by the loader.
    PAGE.get_or_init(|| unsafe {
        Page {
            render: std::mem::transmute::<usize, Render>(slots[0].1),
            render_layer: std::mem::transmute::<usize, RenderLayer>(slots[1].1),
            sidebar_update: std::mem::transmute::<usize, SidebarUpdate>(slots[3].1),
            clone_entity: std::mem::transmute::<usize, CloneEntity>(
                base + build.offset(0x140ef4a0, 0x150a4810),
            ),
            drop_entity_weak: std::mem::transmute::<usize, DropEntityWeak>(
                base + build.offset(0xf0dc080, 0xbae13d0),
            ),
            set_page: std::mem::transmute::<usize, SetPage>(
                base + build.offset(0xac635ba, 0xa6ead44),
            ),
            notify: std::mem::transmute::<usize, Notify>(
                base + build.offset(0x14137970, 0x150ecc30),
            ),
            render_catalog: catalog::render,
            current_page: build.offset(0x65c, 0x614),
        }
    });
    Ok(())
}

pub(super) fn install(base: usize, build: NativeBuild) -> io::Result<()> {
    let [
        (section, original_section),
        (layer, original_layer),
        (once, _),
        (update, _),
    ] = slots(base, build);
    replace_slots(&[(section, render_section as *const () as usize)])?;
    if let Err(error) = replace_slots(&[(layer, render_layer as *const () as usize)]) {
        replace_slots(&[(section, original_section)])?;
        return Err(error);
    }
    let sidebar = update_sidebar as *const () as usize;
    if let Err(error) = replace_slots(&[(once, sidebar), (update, sidebar)]) {
        replace_slots(&[(layer, original_layer)])?;
        replace_slots(&[(section, original_section)])?;
        return Err(error);
    }
    Ok(())
}

fn replace_slots<const N: usize>(slots: &[(usize, usize); N]) -> io::Result<()> {
    let page_size = unsafe { getpagesize() } as usize;
    let start = slots[0].0 / page_size * page_size;
    debug_assert!(
        slots
            .iter()
            .all(|&(address, _)| address / page_size * page_size == start)
    );
    let page = ptr::with_exposed_provenance_mut(start);
    // The checked relocation slots are on one page per call and startup is single-threaded.
    unsafe {
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        let originals = slots.map(|(address, replacement)| {
            let slot = ptr::with_exposed_provenance_mut::<usize>(address);
            slot.replace(replacement)
        });
        if mprotect(page, page_size, PROT_READ) != 0 {
            let error = io::Error::last_os_error();
            for ((address, _), original) in slots.iter().zip(originals) {
                ptr::with_exposed_provenance_mut::<usize>(*address).write(original);
            }
            return Err(error);
        }
    }
    Ok(())
}

unsafe extern "C-unwind" fn update_sidebar(
    capture: *mut SidebarCapture,
    host: *mut c_void,
    host_vtable: *const c_void,
    app: *mut c_void,
) {
    let page = PAGE.get().expect("installed settings page");
    let capture_args = unsafe { &*capture };
    let view = View {
        window: unsafe { (*capture_args.input).window },
        app,
        generation: unsafe { (*capture_args.entity).generation },
        index: unsafe { (*capture_args.entity).index },
    };
    VIEW.set(Some(view));
    if let Some(selection) = PENDING.get().filter(|selection| selection.view == view) {
        // The sidebar closure already runs in the host's entity update.
        // Clone the handle exactly as Phoenix does when building its Context.
        let mut entity = MaybeUninit::uninit();
        unsafe { (page.clone_entity)(entity.as_mut_ptr(), capture_args.entity) };
        let mut context = Context {
            app,
            entity: unsafe { entity.assume_init() },
        };
        unsafe { select_page(page, selection, host, &mut context) };
        unsafe { (page.drop_entity_weak)(context.entity.tail.as_mut_ptr()) };
    }
    unsafe { (page.sidebar_update)(capture, host, host_vtable, app) };
}

pub(super) fn open(window: *mut c_void, app: *mut c_void, tab: Tab) {
    let Some(page) = PAGE.get() else { return };
    let Some(view) = VIEW
        .get()
        .filter(|view| view.window == window && view.app == app)
    else {
        return;
    };
    catalog::clear_dialog();
    // The UI event and the render run on the same UI thread. Retain the
    // entity identity for notification, rather than retaining a Context.
    PENDING.set(Some(Selection { view, tab }));
    notify_settings(page, view);
}

unsafe extern "C-unwind" fn render_layer(
    output: *mut c_void,
    layer: *mut c_void,
    window: *mut c_void,
    context: *const Context,
) -> *mut c_void {
    let page = PAGE.get().expect("installed settings page");
    let result = unsafe { (page.render_layer)(output, layer, window, context) };
    let context = unsafe { &*context };
    LAYER.set(Some(View {
        window,
        app: context.app,
        generation: context.entity.generation,
        index: context.entity.index,
    }));
    let tab = active_tab(window, context.app);
    unsafe { crate::call_timer::watch_updater(context.app, tab == Some(Tab::Updater)) };
    if crate::changelog::visible(window) {
        catalog::render_changelog(output, window, context.app, true);
    } else if let Some(tab) = tab {
        let close = catalog::render_dialog(output, tab, window, context.app);
        catalog::register_escape(window, context.app, tab, close);
    }
    result
}

unsafe extern "C-unwind" fn render_section(
    output: *mut c_void,
    span: u32,
    args: *const SectionArgs,
) -> *mut c_void {
    let page = PAGE.get().expect("installed settings page");
    let section = unsafe { &*args };
    let context = unsafe { &*section.context };
    let view = View {
        window: section.window,
        app: context.app,
        generation: context.entity.generation,
        index: context.entity.index,
    };
    VIEW.set(Some(view));
    let native_page = unsafe { section.host.cast::<u8>().add(page.current_page).read() };

    if let Some(selection) = PENDING.get().filter(|selection| selection.view == view) {
        unsafe { select_page(page, selection, section.host, section.context) };
    } else if native_page != CARRIER_PAGE && selection_for(view).is_some() {
        SELECTION.set(None);
        catalog::clear_dialog();
    }

    if let Some(selection) = selection_for(view) {
        (page.render_catalog)(output, selection.tab)
    } else {
        unsafe { (page.render)(output, span, args) }
    }
}

fn selection_for(view: View) -> Option<Selection> {
    SELECTION.get().filter(|selection| selection.view == view)
}

pub(super) fn selected(window: *mut c_void) -> Option<Tab> {
    SELECTION
        .get()
        .filter(|selection| selection.view.window == window)
        .map(|selection| selection.tab)
}

pub(super) fn active_tab(window: *mut c_void, app: *mut c_void) -> Option<Tab> {
    let view = VIEW
        .get()
        .filter(|view| view.window == window && view.app == app)?;
    selection_for(view).map(|selection| selection.tab)
}

pub(super) fn refresh(window: *mut c_void, app: *mut c_void) {
    if let Some(view) = VIEW
        .get()
        .filter(|view| view.window == window && view.app == app)
    {
        notify_settings(PAGE.get().expect("installed settings page"), view);
    }
}

fn notify_settings(page: &Page, view: View) {
    notify_view(page, view);
    if let Some(layer) = LAYER
        .get()
        .filter(|layer| layer.window == view.window && layer.app == view.app && *layer != view)
    {
        notify_view(page, layer);
    }
}

fn notify_view(page: &Page, view: View) {
    unsafe { (page.notify)(view.app, view.generation, view.index) };
}

unsafe fn select_page(page: &Page, selection: Selection, host: *mut c_void, context: *mut Context) {
    PENDING.set(None);
    SELECTION.set(Some(selection));
    if unsafe { host.cast::<u8>().add(page.current_page).read() } != CARRIER_PAGE {
        unsafe { (page.set_page)(host, CARRIER_PAGE, context) };
    }
}

pub(super) fn refresh_updater(app: *mut c_void) {
    if let Some(view) = VIEW.get().filter(|view| view.app == app)
        && selection_for(view).is_some_and(|selection| selection.tab == Tab::Updater)
    {
        refresh(view.window, app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};

    const CURRENT_PAGE: usize = 0x65c;

    static NOTIFIED: AtomicU8 = AtomicU8::new(0);
    static NATIVE: AtomicU8 = AtomicU8::new(0);
    static CUSTOM: AtomicU8 = AtomicU8::new(0);

    #[test]
    fn opens_from_the_first_sidebar_and_returns_to_discord_after_navigation() {
        assert!(
            PAGE.set(Page {
                render: render_native,
                render_layer: render_native_layer,
                sidebar_update: render_sidebar,
                clone_entity,
                drop_entity_weak,
                set_page,
                notify,
                render_catalog,
                current_page: CURRENT_PAGE,
            })
            .is_ok()
        );
        let mut state = [0u8; CURRENT_PAGE + 1];
        let mut app = 0u8;
        let mut context = Context {
            app: ptr::from_mut(&mut app).cast(),
            entity: Entity {
                generation: 2,
                index: 3,
                tail: [MaybeUninit::new(0); 3],
            },
        };
        let window = ptr::NonNull::<c_void>::dangling().as_ptr();
        let section = SectionArgs {
            host: state.as_mut_ptr().cast(),
            _provider: ptr::null_mut(),
            _vtable: ptr::null(),
            window,
            context: &mut context,
        };
        let input = SidebarInput {
            _provider: ptr::null_mut(),
            window,
        };
        let mut capture = SidebarCapture {
            input: &input,
            entity: &context.entity,
        };
        unsafe { set_page(section.host, 8, section.context) };
        // The sidebar can appear before the content callback has run.
        unsafe { update_sidebar(&mut capture, section.host, ptr::null(), context.app) };
        let click = super::super::CLICK_TABLE.call;
        let mut plugin = Tab::Plugins as u64;
        let click_capture = ptr::from_mut(&mut plugin).cast();
        unsafe { click(click_capture, context.app, window) };
        assert_eq!(NOTIFIED.load(Ordering::Relaxed), 0);
        unsafe { click(click_capture, window, context.app) };
        assert_eq!(NOTIFIED.load(Ordering::Relaxed), 1);
        unsafe { update_sidebar(&mut capture, section.host, ptr::null(), context.app) };
        assert_eq!(state[CURRENT_PAGE], CARRIER_PAGE);
        unsafe { render_section(ptr::null_mut(), 0, &section) };
        assert_eq!(selected(window), Some(Tab::Plugins));
        assert_eq!(CUSTOM.load(Ordering::Relaxed), 1);
        let mut theme = Tab::Themes as u64;
        unsafe { click(ptr::from_mut(&mut theme).cast(), window, context.app) };
        unsafe { render_section(ptr::null_mut(), 0, &section) };
        assert_eq!(selected(window), Some(Tab::Themes));
        let mut updater = Tab::Updater as u64;
        unsafe { click(ptr::from_mut(&mut updater).cast(), window, context.app) };
        unsafe { render_section(ptr::null_mut(), 0, &section) };
        assert_eq!(selected(window), Some(Tab::Updater));
        unsafe { set_page(section.host, 8, section.context) };
        unsafe { render_section(ptr::null_mut(), 0, &section) };
        assert_eq!(selected(window), None);
        // Discord can use the same page for its own entry.
        unsafe { set_page(section.host, CARRIER_PAGE, section.context) };
        unsafe { render_section(ptr::null_mut(), 0, &section) };
        assert_eq!(NATIVE.load(Ordering::Relaxed), 2);
        assert_eq!(CUSTOM.load(Ordering::Relaxed), 3);
    }

    unsafe extern "C-unwind" fn render_sidebar(
        _: *mut SidebarCapture,
        _: *mut c_void,
        _: *const c_void,
        _: *mut c_void,
    ) {
    }

    unsafe extern "C-unwind" fn clone_entity(
        output: *mut Entity,
        entity: *const Entity,
    ) -> *mut Entity {
        unsafe { ptr::copy_nonoverlapping(entity, output, 1) };
        output
    }

    unsafe extern "C-unwind" fn drop_entity_weak(_: *mut MaybeUninit<usize>) {}

    unsafe extern "C-unwind" fn render_native(
        output: *mut c_void,
        _: u32,
        _: *const SectionArgs,
    ) -> *mut c_void {
        NATIVE.fetch_add(1, Ordering::Relaxed);
        output
    }

    unsafe extern "C-unwind" fn render_native_layer(
        output: *mut c_void,
        _: *mut c_void,
        _: *mut c_void,
        _: *const Context,
    ) -> *mut c_void {
        output
    }

    unsafe extern "C-unwind" fn set_page(host: *mut c_void, page: u8, _: *mut Context) {
        unsafe { host.cast::<u8>().add(CURRENT_PAGE).write(page) };
    }

    unsafe extern "C-unwind" fn notify(_: *mut c_void, generation: u32, index: u32) {
        assert_eq!((generation, index), (2, 3));
        NOTIFIED.fetch_add(1, Ordering::Relaxed);
    }

    fn render_catalog(output: *mut c_void, _: Tab) -> *mut c_void {
        CUSTOM.fetch_add(1, Ordering::Relaxed);
        output
    }
}
