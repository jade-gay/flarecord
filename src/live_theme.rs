use std::ffi::c_void;
use std::io;
use std::mem::{MaybeUninit, align_of, size_of, transmute};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

use serde_json::Value;

use crate::client::NativeBuild;
use crate::palette::{COLOR_TOKENS, MODAL_BACKGROUND, is_rgb};
use crate::preferences::Preferences;
use crate::{PROT_READ, PROT_WRITE, apply_saved_theme, getpagesize, mprotect};

type Rgb = [u8; 3];
type Appearance = [Rgb; COLOR_TOKENS.len()];
type Palette = [Appearance; 4];
type ColorTable = [u32; 0xbc4 / size_of::<u32>()];

const ABSENT: u64 = u64::MAX;

#[derive(Clone, Copy)]
#[repr(C)]
struct ColorRef {
    tag: u64,
    ptr: MaybeUninit<*mut u8>,
}

#[repr(C)]
struct ColorLayers {
    active: ColorRef,
    unfiltered: ColorRef,
}

#[repr(C)]
struct ManaTheme {
    source: ColorRef,
    colors: ColorLayers,
    data: [MaybeUninit<u8>; 0x88],
    appearance: u8,
    tail: [MaybeUninit<u8>; 7],
}

#[repr(C)]
struct ColorsArc {
    strong: AtomicUsize,
    weak: AtomicUsize,
    table: ColorTable,
}

const _: () = {
    assert!(size_of::<ManaTheme>() == 0xc0);
    assert!(size_of::<ColorsArc>() == 0xbd8);
};

type SetGlobal = unsafe extern "C-unwind" fn(*mut c_void, *mut ManaTheme);
type SetPool = unsafe extern "C-unwind" fn(usize, *mut ManaTheme, *mut c_void);
type GetGlobal = unsafe extern "C-unwind" fn(*mut c_void) -> *const ManaTheme;
type SyncComponents = unsafe extern "C-unwind" fn(*mut c_void);
type SyncPool = unsafe extern "C-unwind" fn(*const c_void, *mut c_void) -> bool;
type NotifyWindows = unsafe extern "C-unwind" fn(u8, *mut c_void, *const c_void);
type GetColor = unsafe extern "C-unwind" fn(*mut ColorTable, *const u8, usize) -> *mut u32;
type DropLayers = unsafe extern "C-unwind" fn(*mut ColorLayers);
type Allocate = unsafe extern "C-unwind" fn(usize, usize) -> *mut ColorsArc;

struct LiveTheme {
    original: Vec<u8>,
    stock: Palette,
    set_global: SetGlobal,
    set_pool: SetPool,
    get_global: GetGlobal,
    sync_components: SyncComponents,
    sync_pool: SyncPool,
    notify_windows: NotifyWindows,
    notify_location: usize,
    get_color: GetColor,
    drop_layers: DropLayers,
    allocate: Allocate,
}

struct Applied {
    palette: Palette,
    appearance: Option<usize>,
    edited: bool,
}

static NATIVE: OnceLock<LiveTheme> = OnceLock::new();
static APPLIED: RwLock<Option<Applied>> = RwLock::new(None);

pub(crate) fn install(
    base: usize,
    build: NativeBuild,
    original: Vec<u8>,
    desired: &[u8],
) -> io::Result<()> {
    let stock = palette(&original)?;
    let startup = palette(desired)?;
    let slot =
        ptr::with_exposed_provenance_mut::<usize>(base + build.offset(0x18b56b00, 0x19fb4c70));
    let global_slot =
        ptr::with_exposed_provenance_mut::<usize>(base + build.offset(0x18b56b08, 0x19fb4c78));
    let original_pool = base + build.offset(0x1335a770, 0x140d8d10);
    let original_global = base + build.offset(0x13048170, 0x13dbfdd0);
    let page_size = unsafe { getpagesize() } as usize;
    let page = ptr::with_exposed_provenance_mut(slot.addr() / page_size * page_size);
    // The verified call slots share a read-only page. Install before Phoenix starts.
    unsafe {
        if slot.read() != original_pool || global_slot.read() != original_global {
            return Err(io::Error::other("unexpected Mana theme call targets"));
        }
        if mprotect(page, page_size, PROT_READ | PROT_WRITE) != 0 {
            return Err(io::Error::last_os_error());
        }
        slot.write(set_pool as SetPool as usize);
        global_slot.write(set_global as SetGlobal as usize);
        if mprotect(page, page_size, PROT_READ) != 0 {
            slot.write(original_pool);
            global_slot.write(original_global);
            return Err(io::Error::last_os_error());
        }
        NATIVE.get_or_init(|| LiveTheme {
            original,
            stock,
            set_global: transmute::<usize, SetGlobal>(original_global),
            set_pool: transmute::<usize, SetPool>(original_pool),
            get_global: transmute::<usize, GetGlobal>(base + build.offset(0x13055e20, 0x13dcdbf0)),
            sync_components: transmute::<usize, SyncComponents>(
                base + build.offset(0x13364300, 0x140e30e0),
            ),
            sync_pool: transmute::<usize, SyncPool>(base + build.offset(0x1335ab50, 0x140d90f0)),
            notify_windows: transmute::<usize, NotifyWindows>(
                base + build.offset(0x13f32530, 0x14ce1c60),
            ),
            notify_location: base + build.offset(0x184e2b00, 0x193ffff0),
            get_color: transmute::<usize, GetColor>(base + build.offset(0x13f537d1, 0x14d06e0a)),
            drop_layers: transmute::<usize, DropLayers>(
                base + build.offset(0x130c0a10, 0x13e38d00),
            ),
            allocate: transmute::<usize, Allocate>(base + build.offset(0xac9ac57, 0xab6abdb)),
        });
    }
    *APPLIED.write().expect("live theme state") = Some(Applied {
        palette: startup,
        appearance: None,
        edited: false,
    });
    Ok(())
}

pub(crate) fn installed() -> bool {
    NATIVE.get().is_some()
}

fn palette(bytes: &[u8]) -> io::Result<Palette> {
    let data: Value = serde_json::from_slice(bytes)?;
    let themes = data["themes"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing Mana appearances"))?;
    let mut result = [[[0; 3]; COLOR_TOKENS.len()]; 4];
    // Use the appearance IDs in the order of the native color tables.
    for (name, appearance) in ["dark", "light", "midnight", "darker"]
        .into_iter()
        .zip(&mut result)
    {
        let theme = themes
            .iter()
            .find(|theme| theme["id"] == name)
            .ok_or_else(|| io::Error::other("missing Mana appearance"))?;
        for (token, color) in COLOR_TOKENS.into_iter().zip(appearance) {
            let rgb = theme["colors"][token]
                .as_str()
                .and_then(|hex| hex.get(1..7))
                .filter(|rgb| is_rgb(rgb.as_bytes()))
                .ok_or_else(|| io::Error::other("missing Mana color"))?;
            for (index, channel) in color.iter_mut().enumerate() {
                *channel = u8::from_str_radix(&rgb[index * 2..index * 2 + 2], 16)
                    .map_err(io::Error::other)?;
            }
        }
    }
    Ok(result)
}

pub(crate) fn catalog_colors() -> Option<(Option<Rgb>, Option<Rgb>)> {
    let applied = APPLIED.read().ok()?;
    let applied = applied.as_ref()?;
    let appearance = applied.appearance?;
    let colors = applied.palette[appearance];
    let stock = NATIVE.get()?.stock[appearance];
    let changed = |i: usize| (colors[i] != stock[i]).then_some(colors[i]);
    Some((
        (0..MODAL_BACKGROUND).find_map(changed),
        changed(MODAL_BACKGROUND),
    ))
}

pub(crate) struct Change {
    applied: Applied,
    tables: Tables,
}

impl Change {
    // The catalog calls prepare and publish in the same UI event, around the
    // settings write. Prepare validates the complete replacement before saving.
    pub(crate) unsafe fn prepare(app: *mut c_void, prefs: &Preferences) -> io::Result<Self> {
        let native = NATIVE.get().expect("installed live themes");
        let mut bytes = native.original.clone();
        apply_saved_theme(&mut bytes, prefs)?;
        let palette = palette(&bytes)?;
        let current = unsafe { (native.get_global)(app).as_ref() }
            .ok_or_else(|| io::Error::other("Phoenix has no active theme"))?;
        let appearance = usize::from(current.appearance);
        let colors = palette
            .get(appearance)
            .ok_or_else(|| io::Error::other("unknown Phoenix appearance"))?;
        let tables = unsafe { native.recolor(current, colors)? };
        Ok(Self {
            applied: Applied {
                palette,
                appearance: Some(appearance),
                edited: true,
            },
            tables,
        })
    }

    pub(crate) unsafe fn publish(self, app: *mut c_void) {
        let native = NATIVE.get().expect("installed live themes");
        *APPLIED.write().expect("live theme state") = Some(self.applied);
        if !self.tables.changed() {
            return;
        }
        unsafe {
            let mut theme = (native.get_global)(app).read();
            theme.source.retain();
            theme.colors.active.retain();
            theme.colors.unfiltered.retain();
            native.replace(&mut theme, self.tables);
            (native.set_global)(app, &mut theme);
            (native.sync_components)(app);
            if !(native.sync_pool)(ptr::null(), app) {
                (native.notify_windows)(
                    0,
                    app,
                    ptr::with_exposed_provenance(native.notify_location),
                );
            }
        }
    }
}

impl ColorRef {
    const NONE: Self = Self {
        tag: ABSENT,
        ptr: MaybeUninit::uninit(),
    };

    unsafe fn retain(self) {
        if matches!(self.tag, 1 | 2) {
            unsafe {
                (*self.ptr.assume_init().cast::<AtomicUsize>()).fetch_add(1, Ordering::Relaxed)
            };
        }
    }

    unsafe fn table(self) -> io::Result<ColorTable> {
        let offset = match self.tag {
            0 => 0,
            1 => 0x70,
            2 => 0x10,
            _ => return Err(io::Error::other("unknown Mana color reference")),
        };
        let ptr = unsafe { self.ptr.assume_init() };
        if ptr.is_null() {
            return Err(io::Error::other("missing Mana color table"));
        }
        Ok(unsafe { ptr.add(offset).cast::<ColorTable>().read() })
    }
}

struct Tables {
    active: Option<ColorTable>,
    unfiltered: Option<ColorTable>,
}

impl Tables {
    fn changed(&self) -> bool {
        self.active.is_some() || self.unfiltered.is_some()
    }
}

impl LiveTheme {
    unsafe fn recolor(&self, theme: &ManaTheme, colors: &Appearance) -> io::Result<Tables> {
        let active = unsafe { recolor_table(theme.colors.active, colors, self.get_color)? };
        let unfiltered = if theme.colors.unfiltered.tag == ABSENT {
            None
        } else {
            unsafe { recolor_table(theme.colors.unfiltered, colors, self.get_color)? }
        };
        Ok(Tables { active, unfiltered })
    }

    unsafe fn replace(&self, theme: &mut ManaTheme, tables: Tables) {
        let mut previous = ColorLayers {
            active: ColorRef::NONE,
            unfiltered: ColorRef::NONE,
        };
        for (field, table, old) in [
            (
                &mut theme.colors.active,
                tables.active,
                &mut previous.active,
            ),
            (
                &mut theme.colors.unfiltered,
                tables.unfiltered,
                &mut previous.unfiltered,
            ),
        ] {
            if let Some(table) = table {
                // Use the native Arc layout and allocator so cached views can
                // retain old palettes for as long as they need them.
                let arc =
                    unsafe { (self.allocate)(align_of::<ColorsArc>(), size_of::<ColorsArc>()) };
                unsafe {
                    arc.write(ColorsArc {
                        strong: AtomicUsize::new(1),
                        weak: AtomicUsize::new(1),
                        table,
                    })
                };
                *old = std::mem::replace(
                    field,
                    ColorRef {
                        tag: 2,
                        ptr: MaybeUninit::new(arc.cast()),
                    },
                );
            }
        }
        // The active field has no None variant in Phoenix's drop routine.
        if previous.active.tag == ABSENT {
            previous.active.tag = 0;
        }
        unsafe { (self.drop_layers)(&mut previous) };
    }

    unsafe fn apply_current(&self, theme: &mut ManaTheme, global: bool) {
        let appearance = usize::from(theme.appearance);
        let colors = {
            let Ok(mut applied) = APPLIED.write() else {
                return;
            };
            let Some(applied) = applied.as_mut() else {
                return;
            };
            let Some(&colors) = applied.palette.get(appearance) else {
                return;
            };
            if global {
                applied.appearance = Some(appearance);
            }
            // Phoenix already parsed the startup palette. Replace the native
            // colors only after a settings change supersedes it.
            if !applied.edited {
                return;
            }
            colors
        };
        if let Ok(tables) = unsafe { self.recolor(theme, &colors) } {
            unsafe { self.replace(theme, tables) };
        }
    }
}

unsafe extern "C-unwind" fn set_global(app: *mut c_void, theme: *mut ManaTheme) {
    let native = NATIVE.get().expect("installed live themes");
    unsafe {
        native.apply_current(&mut *theme, true);
        (native.set_global)(app, theme);
    }
}

unsafe extern "C-unwind" fn set_pool(index: usize, theme: *mut ManaTheme, app: *mut c_void) {
    let native = NATIVE.get().expect("installed live themes");
    unsafe {
        native.apply_current(&mut *theme, false);
        (native.set_pool)(index, theme, app);
    }
}

unsafe fn recolor_table(
    current: ColorRef,
    colors: &Appearance,
    get_color: GetColor,
) -> io::Result<Option<ColorTable>> {
    let mut table = unsafe { current.table()? };
    let mut changed = false;
    for (token, &[r, g, b]) in COLOR_TOKENS.into_iter().zip(colors) {
        let color = unsafe { (get_color)(&mut table, token.as_ptr(), token.len()) };
        let offset = color.addr().wrapping_sub(table.as_ptr().addr());
        if offset >= size_of::<ColorTable>() || !offset.is_multiple_of(size_of::<u32>()) {
            return Err(io::Error::other("unexpected Mana color lookup"));
        }
        let entry = &mut table[offset / size_of::<u32>()];
        let updated = u32::from_be_bytes([r, g, b, entry.to_be_bytes()[3]]);
        changed |= *entry != updated;
        *entry = updated;
    }
    Ok(changed.then_some(table))
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe extern "C-unwind" fn lookup(
        table: *mut ColorTable,
        name: *const u8,
        len: usize,
    ) -> *mut u32 {
        let name = unsafe { std::slice::from_raw_parts(name, len) };
        let index = COLOR_TOKENS
            .iter()
            .position(|token| token.as_bytes() == name)
            .unwrap();
        unsafe { table.cast::<u32>().add(index) }
    }

    #[test]
    fn live_tables_preserve_opacity_and_unrelated_slots_and_restore_stock() {
        let mut stock = [0x12345642; 0xbc4 / size_of::<u32>()];
        let source = ColorRef {
            tag: 0,
            ptr: MaybeUninit::new(stock.as_mut_ptr().cast()),
        };
        let colors = [[0xca, 0xd3, 0xf5]; COLOR_TOKENS.len()];
        let mut changed = unsafe { recolor_table(source, &colors, lookup) }
            .unwrap()
            .unwrap();
        assert!(
            changed[..COLOR_TOKENS.len()]
                .iter()
                .all(|color| *color == 0xcad3f542)
        );
        assert_eq!(changed[COLOR_TOKENS.len()..], stock[COLOR_TOKENS.len()..]);
        assert!(stock.iter().all(|color| *color == 0x12345642));
        let changed_ref = ColorRef {
            tag: 0,
            ptr: MaybeUninit::new(changed.as_mut_ptr().cast()),
        };
        let restored = unsafe {
            recolor_table(
                changed_ref,
                &[[0x12, 0x34, 0x56]; COLOR_TOKENS.len()],
                lookup,
            )
        }
        .unwrap()
        .unwrap();
        assert_eq!(restored, stock);
        assert!(
            unsafe { recolor_table(source, &[[0x12, 0x34, 0x56]; COLOR_TOKENS.len()], lookup) }
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn live_tables_reject_a_native_lookup_outside_the_color_table() {
        unsafe extern "C-unwind" fn invalid(
            table: *mut ColorTable,
            _: *const u8,
            _: usize,
        ) -> *mut u32 {
            table.wrapping_add(1).cast()
        }
        let mut stock = [0x123456ff; 0xbc4 / size_of::<u32>()];
        let source = ColorRef {
            tag: 0,
            ptr: MaybeUninit::new(stock.as_mut_ptr().cast()),
        };
        assert!(unsafe { recolor_table(source, &[[0; 3]; COLOR_TOKENS.len()], invalid) }.is_err());
        assert!(stock.iter().all(|color| *color == 0x123456ff));
    }
}
