use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{MaybeUninit, transmute};
use std::ptr;

use super::{Div, Element, FULL_WIDTH, Native, StaticText, write};
use crate::client::NativeBuild;
use crate::{notification_volume, volume_multiplier};

const VOLUME_ID: &str = "flarecord-notification-volume";
const MULTIPLIER_ID: &str = "flarecord-volume-multiplier";
const MULTIPLIER_MARKS: [(f32, &str); 9] = [
    (1.0, "1×"),
    (1.5, "1.5×"),
    (2.0, "2×"),
    (2.5, "2.5×"),
    (3.0, "3×"),
    (3.5, "3.5×"),
    (4.0, "4×"),
    (4.5, "4.5×"),
    (5.0, "5×"),
];
const MARKS: [(f32, &str); 5] = [
    (0.0, "0%"),
    (25.0, "25%"),
    (50.0, "50%"),
    (75.0, "75%"),
    (100.0, "100%"),
];

#[repr(C)]
struct Mark {
    label: StaticText,
    value: f32,
}

#[repr(C)]
struct Entity {
    generation: u32,
    index: u32,
    handle: [MaybeUninit<usize>; 3],
}

// Each control retains its own entity in the main GPUI App. Reuse them
// across redraws and when reopening Settings so dragging keeps its state.
thread_local! {
    static ENTITIES: RefCell<[Option<(*mut c_void, Entity)>; 2]> = const { RefCell::new([None, None]) };
}

#[repr(C, align(8))]
struct Slider([MaybeUninit<u8>; 0x390]);

#[repr(C)]
struct SliderState {
    tag: u32,
    value: f32,
    range_end: MaybeUninit<f32>,
    min: f32,
    max: f32,
    step: f32,
}

#[repr(C)]
struct EntityValue {
    data: *mut SliderState,
    vtable: MaybeUninit<*const c_void>,
}

type NewEntity = unsafe extern "C-unwind" fn(*mut Entity, *mut c_void, *const f32) -> *mut Entity;
type GetEntity = unsafe extern "C-unwind" fn(*mut c_void, u32, u32) -> EntityValue;
type NewSlider =
    unsafe extern "C-unwind" fn(*mut Slider, *const u8, usize, *const Entity) -> *mut Slider;
type SliderElement =
    unsafe extern "C-unwind" fn(*mut Element, *mut Slider, *const c_void) -> *mut Element;

#[derive(Clone, Copy)]
pub(super) struct NativeSlider {
    new_entity: NewEntity,
    get_entity: GetEntity,
    new_slider: NewSlider,
    into_element: SliderElement,
}

impl NativeSlider {
    pub(super) fn new(base: usize, build: NativeBuild) -> Self {
        // Verified for the same Phoenix build as the other catalog controls.
        unsafe {
            Self {
                new_entity: transmute::<usize, NewEntity>(
                    base + build.offset(0xaad470f, 0xa539742),
                ),
                get_entity: transmute::<usize, GetEntity>(
                    base + build.offset(0x140dd610, 0x15092520),
                ),
                new_slider: transmute::<usize, NewSlider>(
                    base + build.offset(0x125a2500, 0x13350ce0),
                ),
                into_element: transmute::<usize, SliderElement>(
                    base + build.offset(0x12e2ebe0, 0x13ba2d10),
                ),
            }
        }
    }
}

impl Native {
    pub(in crate::settings::catalog) fn settings_slider(
        &self,
        app: *mut c_void,
        multiplier: bool,
        select: impl FnOnce(f32) -> f32,
    ) -> Option<(Div, f32)> {
        let (id, marks): (&str, &[(f32, &str)]) = if multiplier {
            (MULTIPLIER_ID, &MULTIPLIER_MARKS)
        } else {
            (VOLUME_ID, &MARKS)
        };
        ENTITIES.with_borrow_mut(|entities| unsafe {
            let stored = &mut entities[usize::from(multiplier)];
            let (owner, entity) = stored.get_or_insert_with(|| {
                let mut entity = MaybeUninit::uninit();
                (self.slider.new_entity)(entity.as_mut_ptr(), app, &0.0);
                (app, entity.assume_init())
            });
            if *owner != app {
                return None;
            }
            let state =
                (self.slider.get_entity)(app.byte_add(0x28), entity.generation, entity.index).data;
            if state.addr() <= 1 || (&raw const (*state).tag).read() != 0 {
                return None;
            }
            // The slider writes this single value and notifies the entity
            // during a drag. The layer reads it on the resulting redraw.
            let volume = select((&raw const (*state).value).read());
            (&raw mut (*state).value).write(volume);
            (&raw mut (*state).min).write(if multiplier {
                volume_multiplier::MIN
            } else {
                0.0
            });
            (&raw mut (*state).max).write(if multiplier {
                volume_multiplier::MAX
            } else {
                notification_volume::DEFAULT
            });
            (&raw mut (*state).step).write(if multiplier { 0.5 } else { 0.01 });

            let mut slider = MaybeUninit::<Slider>::uninit();
            let raw = slider.as_mut_ptr();
            (self.slider.new_slider)(raw, id.as_ptr(), id.len(), entity);
            let native_marks =
                (self.allocate)(align_of::<Mark>(), size_of::<Mark>() * marks.len()).cast::<Mark>();
            for (index, (value, label)) in marks.iter().copied().enumerate() {
                native_marks.add(index).write(Mark {
                    label: StaticText::new(label),
                    value,
                });
            }
            // Phoenix owns the marks and consumes the slider as an element.
            write(
                raw.cast(),
                0x20,
                [marks.len(), native_marks.addr(), marks.len()],
            );
            write(raw.cast(), 0xec, true); // The marks and dialog label show the values.
            let mut element = MaybeUninit::uninit();
            (self.slider.into_element)(
                element.as_mut_ptr(),
                raw,
                ptr::with_exposed_provenance(self.caller),
            );
            let mut div = self.stack(true, 0.0);
            write((self.style)(&mut div), 0x1e8, FULL_WIDTH);
            self.push(&mut div, element.as_mut_ptr());
            Some((div, volume))
        })
    }
}
