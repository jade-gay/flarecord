use std::ffi::c_void;
use std::io;
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::OnceLock;

mod catalog;
pub(crate) use catalog::native::{CallbackTable, MousePress, Native as CatalogNative};
mod page;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u64)]
enum Tab {
    Plugins,
    Themes,
    Updater,
}

use crate::client::NativeBuild;
use crate::{PROT_READ, PROT_WRITE, getpagesize, mprotect};

// These addresses and types apply only to the checked Phoenix build.
const HOST_SEPARATOR: u32 = 7;
const ROW_SEPARATOR: u32 = 8;
const CATEGORY: &str = "Flarecord";

#[repr(C)]
struct CategoryLabel {
    kind: usize,
    key: *const u8,
    key_len: usize,
    fallback: *const u8,
    fallback_len: usize,
    hash: u64,
}

// The settings host constructs an entry before the desktop renderer converts it
// into a row. Clickable entries also carry a host and its vtable in the tail.
#[repr(C, align(8))]
struct HostEntry([MaybeUninit<u8>; 0xc8]);

type MakeCategory =
    unsafe extern "C-unwind" fn(*mut HostEntry, *const CategoryLabel) -> *mut HostEntry;
type LowerEntry = unsafe extern "C-unwind" fn(*mut SidebarRow, *mut HostEntry) -> *mut SidebarRow;

#[repr(C)]
struct StaticText {
    tag: u64,
    data: *const u8,
    len: usize,
}

impl StaticText {
    fn new(text: &str) -> Self {
        Self {
            tag: 0x18,
            data: text.as_ptr(),
            len: text.len(),
        }
    }
}

type MakeNavigationRow = unsafe extern "C-unwind" fn(
    *mut HostEntry,
    *const u8,
    usize,
    *const StaticText,
    u16,
    u8,
    u8,
    *const u64,
) -> *mut HostEntry;

type Click = unsafe extern "C-unwind" fn(*mut u8, *mut c_void, *mut c_void);

#[repr(C)]
struct ClickTable {
    drop: Option<unsafe extern "C-unwind" fn(*mut u8)>,
    size: usize,
    align: usize,
    call_once: Click,
    call_mut: Click,
    call: Click,
}

static CLICK_TABLE: ClickTable = ClickTable {
    drop: None,
    size: 32,
    align: 8,
    call_once: tab_clicked,
    call_mut: tab_clicked,
    call: tab_clicked,
};

unsafe extern "C-unwind" fn tab_clicked(capture: *mut u8, window: *mut c_void, app: *mut c_void) {
    // The desktop click adapter removes the event before forwarding.
    let tab = match unsafe { capture.cast::<u64>().read() } {
        0 => Tab::Plugins,
        1 => Tab::Themes,
        2 => Tab::Updater,
        _ => return,
    };
    page::open(window, app, tab);
}

#[repr(C, align(8))]
struct SidebarRow([MaybeUninit<u8>; 0xb0]);

impl SidebarRow {
    fn kind(&self) -> u32 {
        // Phoenix initializes the discriminant of every rendered row.
        unsafe { self.0.as_ptr().cast::<u32>().read() }
    }

    unsafe fn separator(preview: &Preview) -> Self {
        let mut entry = HostEntry([MaybeUninit::new(0); 0xc8]);
        let mut row = MaybeUninit::uninit();
        // The host separator carries only its tag. Conversion gives the
        // renderer the same separator it uses between built-in categories.
        unsafe {
            entry.0.as_mut_ptr().cast::<u32>().write(HOST_SEPARATOR);
            (preview.lower_entry)(row.as_mut_ptr(), &mut entry);
            row.assume_init()
        }
    }

    unsafe fn tab(preview: &Preview, tab: Tab, selected: bool) -> Self {
        let (id, label) = match tab {
            Tab::Plugins => ("flarecord-plugins", "Plugins"),
            Tab::Themes => ("flarecord-themes", "Themes"),
            Tab::Updater => ("flarecord-updater", "Updater"),
        };
        let label = StaticText::new(label);
        let capture = [tab as u64, 0, 0, 0];
        let mut entry = HostEntry([MaybeUninit::new(0); 0xc8]);
        let mut row = MaybeUninit::uninit();
        // The native constructor owns the box. Swap its callback table before
        // the converter wraps the box in the desktop renderer's callback.
        unsafe {
            (preview.make_navigation_row)(
                &mut entry,
                id.as_ptr(),
                id.len(),
                &label,
                0xa2,
                u8::from(selected),
                0,
                capture.as_ptr(),
            );
            entry
                .0
                .as_mut_ptr()
                .cast::<u8>()
                .add(0x58)
                .cast::<*const ClickTable>()
                .write(&CLICK_TABLE);
            (preview.lower_entry)(row.as_mut_ptr(), &mut entry);
            row.assume_init()
        }
    }

    unsafe fn category(preview: &Preview, key: &'static str, text: &'static str) -> Self {
        let label = CategoryLabel {
            // Experience uses this variant for a visible section heading.
            kind: 0,
            key: key.as_ptr(),
            key_len: key.len(),
            fallback: text.as_ptr(),
            fallback_len: text.len(),
            hash: 0,
        };
        let mut entry = HostEntry([MaybeUninit::new(0); 0xc8]);
        let mut row = MaybeUninit::uninit();
        // The heading needs no host context. The converter moves the native
        // label into the renderer's layout and initializes its row variant.
        unsafe {
            (preview.make_category)(&mut entry, &label);
            (preview.lower_entry)(row.as_mut_ptr(), &mut entry);
            row.assume_init()
        }
    }
}

#[repr(C)]
struct Rows {
    capacity: usize,
    data: *mut SidebarRow,
    len: usize,
}

type GrowRows = unsafe extern "C-unwind" fn(*mut Rows);

impl Rows {
    unsafe fn category_position(&self) -> usize {
        if self.len < 2 {
            return 0;
        }

        // Use an existing category boundary so Flarecord sits between native
        // sections. Place it before the last category heading (usually Utility).
        let rows = unsafe { std::slice::from_raw_parts(self.data, self.len) };
        rows.windows(2)
            .rposition(|pair| pair[0].kind() == ROW_SEPARATOR && matches!(pair[1].kind(), 2 | 3))
            .map_or(0, |before| before + 1)
    }

    unsafe fn insert(&mut self, index: usize, row: SidebarRow, grow: GrowRows) {
        if self.len == self.capacity {
            // SAFETY: Phoenix owns this list. Its grow routine takes the
            // native descriptor for a full 0xb0-byte, 8-aligned row list.
            unsafe { grow(self) };
        }
        // Shift existing entries in place. Their ownership stays with Phoenix.
        unsafe {
            let start = self.data.add(index);
            ptr::copy(start, start.add(1), self.len - index);
            start.write(row);
        }
        self.len += 1;
    }
}

#[repr(C)]
struct SidebarProps {
    pinned: Rows,
    rows: Rows,
    trailing: [MaybeUninit<u8>; 0x30],
}

type RenderSidebar = unsafe extern "C-unwind" fn(
    output: *mut c_void,
    props: *mut SidebarProps,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut c_void;

struct Preview {
    render: RenderSidebar,
    grow: GrowRows,
    make_category: MakeCategory,
    make_navigation_row: MakeNavigationRow,
    lower_entry: LowerEntry,
}

static PREVIEW: OnceLock<Preview> = OnceLock::new();

pub fn install_preview(
    base: usize,
    build: NativeBuild,
    saved_theme: bool,
    background: Option<[u8; 3]>,
    dialog_color: Option<[u8; 3]>,
) -> io::Result<()> {
    let address = base + build.offset(0x18a51a30, 0x19eef458);
    let slot = ptr::with_exposed_provenance_mut::<RenderSidebar>(address);
    // The verified build has one call through this resolved, read-only slot.
    if unsafe { slot.cast::<usize>().read() } != base + build.offset(0xfd97a82, 0x103985c0) {
        return Err(io::Error::other("unexpected settings sidebar call target"));
    }

    catalog::prepare(base, build, saved_theme, background, dialog_color);
    page::prepare(base, build)?;
    let page_size = unsafe { getpagesize() } as usize;
    let page = ptr::with_exposed_provenance_mut(address / page_size * page_size);
    // SAFETY: The library constructor runs before Phoenix starts rendering.
    // Only the checked call slot becomes writable, at page granularity.
    unsafe {
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        if let Err(error) = page::install(base, build) {
            mprotect(page, page_size, PROT_READ);
            return Err(error);
        }
        let original = slot.read();
        PREVIEW.get_or_init(|| Preview {
            render: original,
            grow: std::mem::transmute::<usize, GrowRows>(
                base + build.offset(0x119e4340, 0xc31af90),
            ),
            make_category: std::mem::transmute::<usize, MakeCategory>(
                base + build.offset(0xaccd998, 0xa75e416),
            ),
            make_navigation_row: std::mem::transmute::<usize, MakeNavigationRow>(
                base + build.offset(0xab9c711, 0xa615ca2),
            ),
            lower_entry: std::mem::transmute::<usize, LowerEntry>(
                base + build.offset(0xf37734c, 0x10013606),
            ),
        });
        slot.write(render_with_category);
        if mprotect(page, page_size, PROT_READ) != 0 {
            slot.write(original);
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

unsafe extern "C-unwind" fn render_with_category(
    output: *mut c_void,
    props: *mut SidebarProps,
    window: *mut c_void,
    context: *mut c_void,
) -> *mut c_void {
    let settings = PREVIEW.get().expect("installed settings renderer");
    let original = settings.render;
    // SAFETY: The caller transfers these lists to the renderer. Insert into
    // the original allocation while it is still ours to pass on. Phoenix's
    // renderer consumes the rows and frees the allocation with its allocator.
    let props_ref = unsafe { &mut *props };
    let rows = if props_ref.rows.len == 0 && props_ref.pinned.len != 0 {
        &mut props_ref.pinned
    } else {
        &mut props_ref.rows
    };
    if rows.len <= rows.capacity {
        unsafe {
            let index = rows.category_position();
            let has_following_rows = index < rows.len;
            let heading = SidebarRow::category(settings, "FLARECORD_SETTINGS_CATEGORY", CATEGORY);
            let current = page::selected(window);
            rows.insert(index, heading, settings.grow);
            for (offset, tab) in [Tab::Plugins, Tab::Themes, Tab::Updater]
                .into_iter()
                .enumerate()
            {
                let row = SidebarRow::tab(settings, tab, current == Some(tab));
                rows.insert(index + offset + 1, row, settings.grow);
            }
            if has_following_rows {
                rows.insert(index + 4, SidebarRow::separator(settings), settings.grow);
            }
        }
    }
    unsafe { original(output, props, window, context) }
}

pub(crate) fn refresh_updater(app: *mut c_void) {
    page::refresh_updater(app);
}

pub(crate) fn render_changelog(
    output: *mut c_void,
    window: *mut c_void,
    app: *mut c_void,
    underlying: bool,
) {
    catalog::render_changelog(output, window, app, underlying);
}

pub(crate) fn refresh_changelog(window: *mut c_void, app: *mut c_void) {
    page::refresh(window, app);
}

#[cfg(test)]
mod tests {
    use super::{
        CategoryLabel, HOST_SEPARATOR, HostEntry, PREVIEW, Preview, ROW_SEPARATOR, Rows,
        SidebarProps, SidebarRow, render_with_category,
    };
    use std::ffi::c_void;
    use std::mem::{ManuallyDrop, MaybeUninit, offset_of, size_of};
    use std::ptr;

    #[test]
    fn heading_matches_the_native_sidebar_layout() {
        assert_eq!(size_of::<SidebarRow>(), 0xb0);
        assert_eq!(offset_of!(SidebarProps, rows), 0x18);
        assert_eq!(size_of::<SidebarProps>(), 0x60);
        let row = unsafe { SidebarRow::category(&preview(), "TEST_CATEGORY", "Flarecord") };
        let bytes = row.0.as_ptr().cast::<u8>();
        // SAFETY: The heading constructor initializes each tested field.
        unsafe {
            assert_eq!(bytes.cast::<u32>().read(), 2);
            assert_eq!(bytes.add(8).read(), 0x18);
            let label = bytes.add(16).cast::<*const u8>().read();
            let len = bytes.add(24).cast::<usize>().read();
            assert_eq!(std::slice::from_raw_parts(label, len), b"Flarecord");
        }
    }

    #[test]
    fn pointer_click_uses_the_last_callback_slot() {
        assert_eq!(offset_of!(super::ClickTable, call_mut), 0x20);
        assert_eq!(offset_of!(super::ClickTable, call), 0x28);
        assert!(std::ptr::fn_addr_eq(
            super::CLICK_TABLE.call,
            super::tab_clicked as super::Click,
        ));
    }

    #[test]
    fn places_the_category_between_native_separators() {
        PREVIEW.set(preview()).ok().unwrap();

        for use_pinned in [false, true] {
            let mut rows = ManuallyDrop::new(unsafe {
                vec![
                    SidebarRow::category(&preview(), "TEST_FIRST", "Account"),
                    SidebarRow::separator(&preview()),
                    SidebarRow::category(&preview(), "TEST_LAST", "Utility"),
                ]
            });
            let populated = Rows {
                capacity: rows.capacity(),
                data: rows.as_mut_ptr(),
                len: rows.len(),
            };
            let empty = Rows {
                capacity: 0,
                data: ptr::NonNull::dangling().as_ptr(),
                len: 0,
            };
            let (pinned, rows) = if use_pinned {
                (populated, empty)
            } else {
                (empty, populated)
            };
            let mut props = SidebarProps {
                pinned,
                rows,
                trailing: [MaybeUninit::uninit(); 0x30],
            };
            let input = &raw mut props;
            let rendered = unsafe {
                render_with_category(ptr::null_mut(), input, ptr::null_mut(), input.cast())
            };
            assert_eq!(rendered, input.cast());
        }
    }

    #[test]
    fn falls_back_to_the_start_when_no_category_boundary_exists() {
        let mut single = [unsafe { SidebarRow::category(&preview(), "TEST_ONLY", "Existing") }];
        let rows = Rows {
            capacity: 1,
            data: single.as_mut_ptr(),
            len: 1,
        };
        assert_eq!(unsafe { rows.category_position() }, 0);
    }

    fn preview() -> Preview {
        Preview {
            render: consume_sidebar,
            grow: grow_sidebar,
            make_category,
            make_navigation_row,
            lower_entry,
        }
    }

    unsafe extern "C-unwind" fn make_navigation_row(
        entry: *mut HostEntry,
        _id: *const u8,
        _id_len: usize,
        label: *const super::StaticText,
        _icon: u16,
        _selected: u8,
        _danger: u8,
        _: *const u64,
    ) -> *mut HostEntry {
        let label = unsafe { &*label };
        unsafe {
            make_category(
                entry,
                &CategoryLabel {
                    kind: 0,
                    key: ptr::null(),
                    key_len: 0,
                    fallback: label.data,
                    fallback_len: label.len,
                    hash: 0,
                },
            )
        }
    }

    unsafe extern "C-unwind" fn make_category(
        entry: *mut HostEntry,
        label: *const CategoryLabel,
    ) -> *mut HostEntry {
        let label = unsafe { &*label };
        assert_eq!(label.kind, 0);
        let bytes = unsafe { (*entry).0.as_mut_ptr().cast::<u8>() };
        unsafe {
            bytes.cast::<u32>().write(2);
            bytes.add(8).write(0x18);
            bytes.add(16).cast::<*const u8>().write(label.fallback);
            bytes.add(24).cast::<usize>().write(label.fallback_len);
        }
        entry
    }

    unsafe extern "C-unwind" fn lower_entry(
        row: *mut SidebarRow,
        entry: *mut HostEntry,
    ) -> *mut SidebarRow {
        unsafe {
            ptr::copy_nonoverlapping(
                entry.cast::<u8>(),
                row.cast::<u8>(),
                size_of::<SidebarRow>(),
            );
            if entry.cast::<u32>().read() == HOST_SEPARATOR {
                row.cast::<u32>().write(ROW_SEPARATOR);
            }
        };
        row
    }

    unsafe extern "C-unwind" fn grow_sidebar(rows: *mut Rows) {
        let rows = unsafe { &mut *rows };
        let mut owned =
            ManuallyDrop::new(unsafe { Vec::from_raw_parts(rows.data, rows.len, rows.capacity) });
        owned.reserve(1);
        rows.data = owned.as_mut_ptr();
        rows.capacity = owned.capacity();
    }

    unsafe extern "C-unwind" fn consume_sidebar(
        _output: *mut c_void,
        props: *mut SidebarProps,
        _window: *mut c_void,
        expected: *mut c_void,
    ) -> *mut c_void {
        assert_eq!(props.cast::<c_void>(), expected);
        let props = unsafe { &*props };
        let (rows, other) = if props.rows.len == 0 {
            (&props.pinned, &props.rows)
        } else {
            (&props.rows, &props.pinned)
        };
        assert_eq!(other.len, 0);
        let owned = unsafe { Vec::from_raw_parts(rows.data, rows.len, rows.capacity) };
        assert_eq!(owned.len(), 8);
        for (row, label) in owned.iter().zip([
            Some("Account"),
            None,
            Some("Flarecord"),
            Some("Plugins"),
            Some("Themes"),
            Some("Updater"),
            None,
            Some("Utility"),
        ]) {
            let Some(label) = label else {
                assert_eq!(row.kind(), ROW_SEPARATOR);
                continue;
            };
            let bytes = row.0.as_ptr().cast::<u8>();
            let pointer = unsafe { bytes.add(16).cast::<*const u8>().read() };
            let len = unsafe { bytes.add(24).cast::<usize>().read() };
            assert_eq!(
                unsafe { std::slice::from_raw_parts(pointer, len) },
                label.as_bytes()
            );
        }
        expected
    }
}
