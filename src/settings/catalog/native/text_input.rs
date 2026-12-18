use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{MaybeUninit, transmute};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{Div, Element, Native, StaticText};
use crate::client::NativeBuild;

#[repr(C)]
struct Entity {
    generation: u32,
    index: u32,
    rest: [MaybeUninit<usize>; 3],
}
#[repr(C)]
struct EntityValue {
    data: *mut u8,
    table: MaybeUninit<*const c_void>,
}
#[repr(C, align(8))]
struct TextInput([MaybeUninit<u8>; 0x310]);
#[repr(C, align(8))]
struct Text([MaybeUninit<u8>; 24]);
#[repr(C)]
struct ArcText {
    data: *const u8,
    len: usize,
}

type NewEntity = unsafe extern "C-unwind" fn(*mut Entity, *mut c_void, *mut c_void) -> *mut Entity;
type GetEntity = unsafe extern "C-unwind" fn(*mut c_void, u32, u32) -> EntityValue;
type GetText = unsafe extern "C-unwind" fn(*mut Text, *const u8, *mut c_void) -> *mut Text;
type NewInput = unsafe extern "C-unwind" fn(*mut TextInput, *const Entity) -> *mut TextInput;
type IntoElement = unsafe extern "C-unwind" fn(*mut Element, *mut TextInput) -> *mut Element;
type DropArc = unsafe extern "C-unwind" fn(*mut ArcText);

#[derive(Clone, Copy)]
pub(super) struct NativeTextInput {
    new_entity: NewEntity,
    get_entity: GetEntity,
    get_text: GetText,
    new_input: NewInput,
    into_element: IntoElement,
    drop_arc: DropArc,
}

thread_local! { static SITE:RefCell<Option<(*mut c_void,Entity)>>=const{RefCell::new(None)}; }

impl NativeTextInput {
    pub(super) fn new(base: usize, build: NativeBuild) -> Self {
        let address = |old, new| base + build.offset(old, new);
        unsafe {
            Self {
                new_entity: transmute::<usize, NewEntity>(address(0xabc58d3, 0xa63c60f)),
                get_entity: transmute::<usize, GetEntity>(address(0x140dd610, 0x15092520)),
                get_text: transmute::<usize, GetText>(address(0x1325b650, 0x13fd8790)),
                new_input: transmute::<usize, NewInput>(address(0x12a74a00, 0x1380c010)),
                into_element: transmute::<usize, IntoElement>(address(0x12e9bcf0, 0x13c0f2e0)),
                drop_arc: transmute::<usize, DropArc>(address(0x118911e0, 0x126d5470)),
            }
        }
    }

    unsafe fn release(&self, text: &Text) {
        // Inline strings leave unused storage uninitialized. Read the tag
        // byte first, and the pointer/length only for the heap variant.
        if unsafe { text.0[0].assume_init() } == 0x19 {
            let arc = unsafe { text.0.as_ptr().add(8).cast::<ArcText>().read() };
            let count = unsafe { &*arc.data.cast::<AtomicUsize>() };
            if count.fetch_sub(1, Ordering::Release) == 1 {
                std::sync::atomic::fence(Ordering::Acquire);
                let mut arc = arc;
                unsafe { (self.drop_arc)(&mut arc) };
            }
        }
    }

    pub(super) fn read(&self, app: *mut c_void) -> Option<String> {
        SITE.with_borrow(|stored| unsafe {
            let (owner, entity) = stored.as_ref()?;
            if *owner != app {
                return None;
            }
            let field = (self.get_entity)(app.byte_add(0x28), entity.generation, entity.index).data;
            if field.addr() <= 1 || field.add(0x40).read() != 0xff {
                return None;
            }
            let mut text = MaybeUninit::uninit();
            (self.get_text)(text.as_mut_ptr(), field, app);
            let text = text.assume_init();
            let tag = text.0[0].assume_init();
            let bytes = if tag < 0x18 {
                slice::from_raw_parts(ptr::from_ref(&text).cast::<u8>().add(1), tag as usize)
            } else {
                let arc = text.0.as_ptr().add(8).cast::<ArcText>().read();
                let data = if tag == 0x19 {
                    arc.data.add(16)
                } else {
                    arc.data
                };
                slice::from_raw_parts(data, arc.len)
            };
            let result = str::from_utf8(bytes).ok().map(str::to_owned);
            self.release(&text);
            result
        })
    }
}

impl Native {
    pub(in crate::settings::catalog) fn site_input(
        &self,
        app: *mut c_void,
        window: *mut c_void,
        initial: Option<&str>,
    ) -> Option<Div> {
        SITE.with_borrow_mut(|stored| unsafe {
            let created = stored.is_none();
            let (owner, entity) = stored.get_or_insert_with(|| {
                let mut entity = MaybeUninit::uninit();
                (self.text_input.new_entity)(entity.as_mut_ptr(), app, window);
                (app, entity.assume_init())
            });
            if *owner != app {
                return None;
            }
            let field =
                (self.text_input.get_entity)(app.byte_add(0x28), entity.generation, entity.index)
                    .data;
            if field.addr() <= 1 {
                return None;
            }
            if let Some(initial) = initial.or(created.then_some(crate::link_replacer::DEFAULT_SITE))
            {
                // FieldState applies and consumes this pending SharedString
                // during its own render. This is the same slot set_value sets.
                let pending = field.add(0x40).cast::<Text>();
                if pending.cast::<u8>().read() != 0xff {
                    self.text_input.release(&*pending);
                }
                pending.cast::<StaticText>().write(self.string(initial));
            }
            let mut input = MaybeUninit::uninit();
            (self.text_input.new_input)(input.as_mut_ptr(), entity);
            let mut input = input.assume_init();
            input
                .0
                .as_mut_ptr()
                .add(0x1d8)
                .cast::<StaticText>()
                .write(StaticText::new("fxtwitter.com"));
            let mut element = MaybeUninit::uninit();
            (self.text_input.into_element)(element.as_mut_ptr(), &mut input);
            let mut container = self.stack(true, 0.0);
            self.push(&mut container, element.as_mut_ptr());
            Some(container)
        })
    }

    pub(in crate::settings::catalog) fn read_site_input(&self, app: *mut c_void) -> Option<String> {
        self.text_input.read(app)
    }
}
