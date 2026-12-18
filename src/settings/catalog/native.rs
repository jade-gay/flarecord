mod slider;
mod text_input;

use std::ffi::c_void;
use std::mem::{MaybeUninit, transmute};
use std::ptr;

use std::cell::Cell;

use super::{FILTER_DISMISS, close_dialog, dispatch};
use crate::client::NativeBuild;
use crate::settings::StaticText;

const FULL_WIDTH: u64 = 0x3f80_0000_0000_0002;
const FILTER_WIDTH: f32 = 340.0;
const FILTER_HEIGHT: f32 = 40.0;
const CARD: [u8; 3] = [57, 58, 65];
const BORDER: [u8; 3] = [66, 69, 75];
const TEXT: [u8; 3] = [224, 227, 232];
const MUTED: [u8; 3] = [189, 194, 202];
const BRAND: [u8; 3] = [88, 101, 242];

#[derive(Clone, Copy)]
struct CatalogColors {
    card: [u8; 3],
    border: [u8; 3],
    filter: [u8; 3],
    text: [u8; 3],
    icon: [u8; 3],
}

impl CatalogColors {
    fn new(background: Option<[u8; 3]>) -> Self {
        let Some(background) = background else {
            return Self {
                card: CARD,
                border: BORDER,
                filter: [49, 53, 57],
                text: TEXT,
                icon: MUTED,
            };
        };
        let text = foreground(background);
        let card = mix(background, text, 13);
        Self {
            card,
            border: mix(background, text, 22),
            filter: mix(background, text, 8),
            text,
            icon: mix(text, card, 18),
        }
    }
}

pub(super) fn foreground(color: [u8; 3]) -> [u8; 3] {
    let [r, g, b] = color.map(u32::from);
    if 299 * r + 587 * g + 114 * b > 150_000 {
        [25, 29, 34]
    } else {
        TEXT
    }
}

fn mix(base: [u8; 3], tint: [u8; 3], percentage: u16) -> [u8; 3] {
    std::array::from_fn(|i| {
        let base = u16::from(base[i]);
        let tint = u16::from(tint[i]);
        ((base * (100 - percentage) + tint * percentage + 50) / 100) as u8
    })
}

#[repr(C, align(8))]
pub(super) struct Div([MaybeUninit<u8>; 0x88]);

#[repr(C, align(8))]
struct Button([MaybeUninit<u8>; 0x330]);

#[repr(C, align(8))]
struct Switch([MaybeUninit<u8>; 0x258]);

#[repr(C, align(8))]
struct Element([MaybeUninit<u8>; 0x20]);

#[repr(C, align(8))]
struct Dismiss([MaybeUninit<u8>; 0xa8]);

type NewDiv = unsafe extern "C-unwind" fn(*mut Div, *const c_void) -> *mut Div;
type DivStyle = unsafe extern "C-unwind" fn(*mut Div) -> *mut u8;
type TransformDiv = unsafe extern "C-unwind" fn(*mut Div, *mut Div) -> *mut Div;
type NameDiv = unsafe extern "C-unwind" fn(*mut Div, *mut Div, *const u8, usize) -> *mut Div;
type ChildDiv = unsafe extern "C-unwind" fn(*mut Div, *mut Div, *mut Div) -> *mut Div;
type ChildButton = unsafe extern "C-unwind" fn(*mut Div, *mut Div, *mut Button) -> *mut Div;
type NewButton =
    unsafe extern "C-unwind" fn(*mut Button, *const u8, usize, *const StaticText) -> *mut Button;
type NewSwitch = unsafe extern "C-unwind" fn(*mut Switch, *const u8, usize, u8) -> *mut Switch;
type SwitchDiv = unsafe extern "C-unwind" fn(*mut Div, *mut Switch) -> *mut Div;
type StringElement = unsafe extern "C-unwind" fn(*mut Element, *const StaticText) -> *mut Element;
type PushElement = unsafe extern "C-unwind" fn(*mut c_void, *mut Element);
type DivElement = unsafe extern "C-unwind" fn(*mut c_void, *mut Div) -> *mut c_void;
type Allocate = unsafe extern "C-unwind" fn(usize, usize) -> *mut u8;
#[repr(C)]
struct PressListener {
    data: *mut u64,
    callback: *const CallbackTable<MousePress>,
}

#[repr(C)]
struct PressListeners {
    capacity: usize,
    data: *mut PressListener,
    len: usize,
}

type GrowPressListeners = unsafe extern "C-unwind" fn(*mut PressListeners);
type IsHovered = unsafe extern "C-unwind" fn(*const c_void, *const c_void) -> bool;
type BuildDismiss = unsafe extern "C-unwind" fn(
    *mut Dismiss,
    *const u8,
    usize,
    u8,
    *const [u64; 4],
) -> *mut Dismiss;
type RegisterDismiss = unsafe extern "C-unwind" fn(*mut Dismiss, *mut c_void, *mut c_void);

#[derive(Clone, Copy)]
pub(crate) struct Native {
    colors: CatalogColors,
    caller: usize,
    new_div: NewDiv,
    flex: TransformDiv,
    column: TransformDiv,
    name: NameDiv,
    style: DivStyle,
    child: ChildDiv,
    child_button: ChildButton,
    button: NewButton,
    new_switch: NewSwitch,
    switch_div: SwitchDiv,
    string_element: StringElement,
    push_element: PushElement,
    finish: DivElement,
    allocate: Allocate,
    grow_press: GrowPressListeners,
    is_hovered: IsHovered,
    build_dismiss: BuildDismiss,
    register_dismiss: RegisterDismiss,
    slider: slider::NativeSlider,
    text_input: text_input::NativeTextInput,
}

// Each slot is a Rust Fn vtable. The shared slot receives the payload at Rc + 16.
#[repr(C)]
pub(crate) struct CallbackTable<F> {
    drop: Option<unsafe extern "C-unwind" fn(*mut u64)>,
    size: usize,
    align: usize,
    once: F,
    mutable: F,
    shared: F,
}

impl<F: Copy> CallbackTable<F> {
    const fn new(call: F) -> Self {
        Self {
            drop: None,
            size: 8,
            align: 8,
            once: call,
            mutable: call,
            shared: call,
        }
    }

    pub(crate) const fn with_capture(call: F, size: usize) -> Self {
        Self {
            size,
            ..Self::new(call)
        }
    }

    const fn zero_sized(call: F) -> Self {
        Self {
            size: 0,
            align: 1,
            ..Self::new(call)
        }
    }
}

type ButtonClick = unsafe extern "C-unwind" fn(*const u64, *const c_void, *mut c_void, *mut c_void);
type SwitchClick = unsafe fn(*const u64, u8, *mut c_void, *mut c_void);
type ModalClose = unsafe extern "C-unwind" fn(*const u64, *mut c_void, *mut c_void);
pub(crate) type MousePress =
    unsafe fn(*const u64, *const c_void, u8, *const c_void, *mut c_void, *mut c_void);

static BUTTON_CLICK: CallbackTable<ButtonClick> = CallbackTable::new(button_clicked);
static SWITCH_CLICK: CallbackTable<SwitchClick> = CallbackTable::new(switch_clicked);
static DISMISS: CallbackTable<ModalClose> = CallbackTable {
    size: 0x20,
    ..CallbackTable::new(modal_closed)
};
static SCRIM_PRESS: CallbackTable<MousePress> = CallbackTable::zero_sized(scrim_pressed);
static MENU_PRESS: CallbackTable<MousePress> = CallbackTable::zero_sized(menu_pressed);
static DIALOG_PRESS: CallbackTable<MousePress> = CallbackTable::zero_sized(dialog_pressed);
static FILTER_OUTSIDE_PRESS: CallbackTable<MousePress> =
    CallbackTable::zero_sized(filter_outside_pressed);
static CONTROL_PRESS: CallbackTable<MousePress> = CallbackTable {
    size: 16,
    ..CallbackTable::new(control_pressed)
};

thread_local! {
    static PRESS_INSIDE: Cell<bool> = const { Cell::new(false) };
}

unsafe extern "C-unwind" fn modal_closed(id: *const u64, window: *mut c_void, app: *mut c_void) {
    dispatch(unsafe { id.read() }, None, window, app);
}

unsafe fn scrim_pressed(
    _: *const u64,
    _: *const c_void,
    phase: u8,
    hitbox: *const c_void,
    window: *mut c_void,
    app: *mut c_void,
) {
    if phase == 1 {
        PRESS_INSIDE.set(false);
    } else if phase == 0
        && super::NATIVE
            .get()
            .is_some_and(|native| unsafe { (native.is_hovered)(hitbox, window) })
    {
        // App::propagate_event false keeps the mouse press out of Settings.
        unsafe { app.cast::<u8>().add(0x5e8).write(0) };
        if !PRESS_INSIDE.replace(false) {
            close_dialog(window, app);
        }
    }
}

unsafe fn dialog_pressed(
    _: *const u64,
    _: *const c_void,
    phase: u8,
    hitbox: *const c_void,
    window: *mut c_void,
    _: *mut c_void,
) {
    if phase == 0
        && super::NATIVE
            .get()
            .is_some_and(|native| unsafe { (native.is_hovered)(hitbox, window) })
    {
        PRESS_INSIDE.set(true);
    }
}

unsafe fn menu_pressed(
    _: *const u64,
    _: *const c_void,
    phase: u8,
    hitbox: *const c_void,
    window: *mut c_void,
    app: *mut c_void,
) {
    if phase == 0
        && super::NATIVE
            .get()
            .is_some_and(|native| unsafe { (native.is_hovered)(hitbox, window) })
    {
        // Menu padding and its scroll viewport count as inside presses too.
        unsafe { app.cast::<u8>().add(0x5e8).write(0) };
    }
}

unsafe fn filter_outside_pressed(
    _: *const u64,
    _: *const c_void,
    phase: u8,
    _: *const c_void,
    window: *mut c_void,
    app: *mut c_void,
) {
    if phase == 0 {
        dispatch(FILTER_DISMISS, None, window, app);
    }
}

unsafe fn control_pressed(
    data: *const u64,
    _: *const c_void,
    phase: u8,
    hitbox: *const c_void,
    window: *mut c_void,
    app: *mut c_void,
) {
    if phase != 0
        || !super::NATIVE
            .get()
            .is_some_and(|native| unsafe { (native.is_hovered)(hitbox, window) })
    {
        return;
    }
    unsafe { app.cast::<u8>().add(0x5e8).write(0) };
    let [action, value] = unsafe { data.cast::<[u64; 2]>().read() };
    let checked = match value {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    dispatch(action, checked, window, app);
}

unsafe extern "C-unwind" fn button_clicked(
    id: *const u64,
    _: *const c_void,
    window: *mut c_void,
    app: *mut c_void,
) {
    dispatch(unsafe { id.read() }, None, window, app);
}

unsafe fn switch_clicked(id: *const u64, value: u8, window: *mut c_void, app: *mut c_void) {
    dispatch(unsafe { id.read() }, Some(value != 0), window, app);
}

impl Native {
    pub(super) fn with_background(self, color: Option<[u8; 3]>) -> Self {
        Self {
            colors: CatalogColors::new(color),
            ..self
        }
    }

    pub(crate) fn new(base: usize, build: NativeBuild, background: Option<[u8; 3]>) -> Self {
        // The launcher and loader have both verified the Phoenix build.
        unsafe {
            Self {
                colors: CatalogColors::new(background),
                caller: base + build.offset(0x17f48c40, 0x193ffff0),
                new_div: transmute::<usize, NewDiv>(base + build.offset(0x141a6f30, 0x1515c0f0)),
                flex: transmute::<usize, TransformDiv>(base + build.offset(0x141ebd50, 0x151a0ee0)),
                column: transmute::<usize, TransformDiv>(
                    base + build.offset(0x141ec070, 0x151a1200),
                ),
                name: transmute::<usize, NameDiv>(base + build.offset(0x13d8faa0, 0x14b0c0c0)),
                style: transmute::<usize, DivStyle>(base + build.offset(0x141cca40, 0x15181c40)),
                child: transmute::<usize, ChildDiv>(base + build.offset(0x14065da0, 0x1501b400)),
                child_button: transmute::<usize, ChildButton>(
                    base + build.offset(0x10b01814, 0x11882cb8),
                ),
                button: transmute::<usize, NewButton>(base + build.offset(0x1254f87c, 0x132edff3)),
                new_switch: transmute::<usize, NewSwitch>(
                    base + build.offset(0x10774c63, 0x11394f42),
                ),
                switch_div: transmute::<usize, SwitchDiv>(
                    base + build.offset(0xab84d0b, 0xa6290fa),
                ),
                string_element: transmute::<usize, StringElement>(
                    base + build.offset(0x13fa4250, 0x14f58570),
                ),
                push_element: transmute::<usize, PushElement>(
                    base + build.offset(0x140611a0, 0x150166d0),
                ),
                finish: transmute::<usize, DivElement>(base + build.offset(0x141ec200, 0x151a1390)),
                allocate: transmute::<usize, Allocate>(base + build.offset(0xac9ac57, 0xab6abdb)),
                grow_press: transmute::<usize, GrowPressListeners>(
                    base + build.offset(0xf0c82f0, 0xa708780),
                ),
                is_hovered: transmute::<usize, IsHovered>(
                    base + build.offset(0x14147060, 0x150fc130),
                ),
                build_dismiss: transmute::<usize, BuildDismiss>(
                    base + build.offset(0xaba788d, 0xa61d6f7),
                ),
                register_dismiss: transmute::<usize, RegisterDismiss>(
                    base + build.offset(0x132946c0, 0x14011f70),
                ),
                slider: slider::NativeSlider::new(base, build),
                text_input: text_input::NativeTextInput::new(base, build),
            }
        }
    }

    pub(super) fn stack(&self, vertical: bool, gap: f32) -> Div {
        let mut div = MaybeUninit::uninit();
        let mut flex = MaybeUninit::uninit();
        unsafe {
            (self.new_div)(div.as_mut_ptr(), ptr::with_exposed_provenance(self.caller));
            (self.flex)(flex.as_mut_ptr(), div.as_mut_ptr());
            let mut div = if vertical {
                (self.column)(div.as_mut_ptr(), flex.as_mut_ptr());
                div.assume_init()
            } else {
                flex.assume_init()
            };
            let style = (self.style)(&mut div);
            write(style, 0x1b8, pixels(gap));
            write(style, 0x1c0, pixels(gap));
            div
        }
    }

    pub(super) fn page(&self) -> Div {
        let mut div = self.stack(true, 16.0);
        unsafe {
            let style = (self.style)(&mut div);
            write(style, 0x1e8, FULL_WIDTH);
            write(style, 0x208, pixels(696.0));
            write(style, 0x198, pixels(8.0));
            write(style, 0x1a8, pixels(24.0));
            write(style, 0xf0, 1u32);
            write(style, 0xf4, 0.0f32); // Keep the full height inside the scroll viewport.
        }
        div
    }

    pub(super) fn scroll_page(&self, content: Div, id: &'static str) -> Div {
        let mut shell = self.stack(true, 0.0);
        let mut labeled = MaybeUninit::uninit();
        unsafe {
            let style = (self.style)(&mut shell);
            write(style, 0x1e8, FULL_WIDTH);
            write(style, 0x1f0, FULL_WIDTH);
            write(style, 0x279, 4u8);
            write(style, 0x271, 3u8); // Overflow::Scroll on the vertical axis.
            // GPUI stores scrolling state under the element ID across redraws.
            (self.name)(labeled.as_mut_ptr(), &mut shell, id.as_ptr(), id.len());
            self.child(labeled.assume_init(), content)
        }
    }

    pub(super) fn card_grid(&self) -> Div {
        let mut grid = self.stack(false, 16.0);
        unsafe {
            let style = (self.style)(&mut grid);
            write(style, 0x276, 1u8); // Wrap narrow panes to one column.
        }
        grid
    }

    pub(super) fn tile(&self) -> Div {
        let mut card = self.card();
        unsafe {
            let style = (self.style)(&mut card);
            write(style, 0x1e8, pixels(250.0));
            write(style, 0x1f8, pixels(250.0));
            write(style, 0x208, pixels(340.0));
            write(style, 0x200, pixels(98.0));
            write(style, 0xf0, 1u32);
            write(style, 0xf4, 1.0f32);
        }
        card
    }

    pub(super) fn card(&self) -> Div {
        let mut div = self.stack(true, 8.0);
        unsafe {
            let style = (self.style)(&mut div);
            for offset in [0x198, 0x1a0, 0x1a8, 0x1b0] {
                write(style, offset, pixels(12.0));
            }
            for offset in [0x130, 0x138, 0x140, 0x148] {
                write(style, offset, pixels(8.0));
            }
            for offset in [0x110, 0x118, 0x120, 0x128] {
                write(style, offset, pixels(1.0));
            }
            write(style, 0x250, 1u32);
            write(style, 0x254, hsla(self.colors.border));
            solid_fill(style, hsla(self.colors.card));
        }
        div
    }

    pub(super) fn card_header(&self) -> Div {
        let mut row = self.stack(false, 8.0);
        unsafe {
            let style = (self.style)(&mut row);
            write(style, 0x279, 4u8); // Center vertically.
            write(style, 0x27c, 6u8); // Place the toggle at the far edge.
        }
        row
    }

    pub(super) fn description(&self, text: &str) -> Div {
        self.line(text, 14.0, 400.0, self.colors.text)
    }

    pub(super) fn line(&self, text: &str, size: f32, weight: f32, color: [u8; 3]) -> Div {
        let mut div = self.stack(true, 0.0);
        unsafe {
            let style = (self.style)(&mut div);
            write(style, 0x38, pixels(size));
            write(style, 0x58, pixels(size + 4.0));
            write(style, 0x30, 1u32);
            write(style, 0x34, weight);
            write(style, 0x88, 1u32);
            write(style, 0x8c, hsla(color));
        }
        self.push_text(&mut div, text);
        div
    }

    pub(super) fn overlay(&self, output: *mut c_void, dialog: Div, color: [u8; 3]) {
        let layer = self.dialog_layer(dialog, color, Some(output), false);
        self.finish(layer, output);
    }

    pub(super) fn addon_overlay(
        &self,
        output: *mut c_void,
        dialog: Div,
        color: [u8; 3],
        dropdown_open: bool,
    ) {
        let layer = self.dialog_layer(dialog, color, Some(output), dropdown_open);
        self.finish(layer, output);
    }

    pub(super) fn modal_element(&self, output: *mut c_void, dialog: Div, color: [u8; 3]) {
        let layer = self.dialog_layer(dialog, color, None, false);
        self.finish(layer, output);
    }

    fn dialog_layer(
        &self,
        mut dialog: Div,
        color: [u8; 3],
        underlying: Option<*mut c_void>,
        dropdown_open: bool,
    ) -> Div {
        let mut scrim = self.full_layer();
        let mut root = self.full_layer();
        unsafe {
            let style = (self.style)(&mut dialog);
            write(style, 0x1e8, pixels(680.0));
            write(style, 0x208, fraction(0.94));
            write(style, 0x210, fraction(0.90));
            // Let the anchored menu extend beyond the short Macchiato dialog.
            // Other dialogs retain their vertical scroll viewport.
            write(style, 0x271, if dropdown_open { 0u8 } else { 3u8 });
            for offset in [0x198, 0x1a0, 0x1a8, 0x1b0] {
                write(style, offset, pixels(24.0));
            }
            for offset in [0x130, 0x138, 0x140, 0x148] {
                write(style, offset, pixels(12.0));
            }
            for offset in [0x110, 0x118, 0x120, 0x128] {
                write(style, offset, pixels(1.0));
            }
            solid_fill(style, hsla(color));
            write(style, 0x250, 1u32);
            write(
                style,
                0x254,
                hsla(color.map(|channel| channel.saturating_add(15))),
            );
            self.listen_press(&mut dialog, &DIALOG_PRESS);
            let style = (self.style)(&mut scrim);
            write(style, 0x279, 4u8);
            write(style, 0x27c, 4u8);
            solid_fill(style, [0.0, 0.0, 0.0, 0.70]);
            self.listen_press(&mut scrim, &SCRIM_PRESS);
            // Move Phoenix's original layer into the wrapper before replacing its return slot.
            if let Some(output) = underlying {
                self.push(&mut root, output.cast());
            }
        }
        let scrim = self.child(scrim, dialog);
        self.child(root, scrim)
    }

    pub(super) fn register_escape(&self, window: *mut c_void, app: *mut c_void, close: u64) {
        let mut dismiss = MaybeUninit::<Dismiss>::uninit();
        let name = b"flarecord-addon-dialog";
        let payload = [close, 0, 0, 0];
        unsafe {
            let raw = dismiss.as_mut_ptr();
            // Give the open catalog control priority over User Settings.
            (self.build_dismiss)(raw, name.as_ptr(), name.len(), 0xf, &payload);
            write(raw.cast(), 0x58, &raw const DISMISS);
            (self.register_dismiss)(raw, window, app);
        }
    }

    fn full_layer(&self) -> Div {
        let mut div = self.stack(true, 0.0);
        unsafe {
            let style = (self.style)(&mut div);
            write(style, 0x275, 1u8);
            for offset in [0x1c8, 0x1d0, 0x1d8, 0x1e0] {
                write(style, offset, pixels(0.0));
            }
            write(style, 0x1e8, FULL_WIDTH);
            write(style, 0x1f0, FULL_WIDTH);
        }
        div
    }

    unsafe fn listen_press(&self, div: &mut Div, handler: &'static CallbackTable<MousePress>) {
        unsafe { self.listen(div, ptr::dangling_mut(), handler) };
    }

    unsafe fn listen(
        &self,
        div: &mut Div,
        data: *mut u64,
        handler: &'static CallbackTable<MousePress>,
    ) {
        unsafe {
            let interactivity = div.0.as_mut_ptr().add(8).cast::<*mut u8>().read();
            let listeners = &mut *interactivity.add(0x198).cast::<PressListeners>();
            // Phoenix's own grow routine preserves allocator ownership for the
            // vector of boxed mouse callbacks.
            if listeners.len == listeners.capacity {
                (self.grow_press)(listeners);
            }
            listeners.data.add(listeners.len).write(PressListener {
                data,
                callback: handler,
            });
            listeners.len += 1;
        }
    }

    pub(crate) unsafe fn hovered(&self, hitbox: *const c_void, window: *mut c_void) -> bool {
        unsafe { (self.is_hovered)(hitbox, window) }
    }

    pub(crate) unsafe fn wrap_message_row(
        &self,
        output: *mut c_void,
        data: [u64; 2],
        handler: &'static CallbackTable<MousePress>,
    ) {
        let mut root = self.stack(true, 0.0);
        unsafe {
            let capture = (self.allocate)(8, size_of::<[u64; 2]>()).cast::<[u64; 2]>();
            capture.write(data);
            self.listen(&mut root, capture.cast(), handler);
            self.push(&mut root, output.cast());
        }
        self.finish(root, output);
    }

    fn control_press(&self, div: Div, action: u64, checked: Option<bool>) -> Div {
        let mut hit_area = self.full_layer();
        unsafe {
            let data = (self.allocate)(8, 16).cast::<u64>();
            let value = checked.map_or(0, |checked| u64::from(checked) + 1);
            data.cast::<[u64; 2]>().write([action, value]);
            write((self.style)(&mut hit_area), 0x27d, 5u8);
            self.listen(&mut hit_area, data, &CONTROL_PRESS);
        }
        self.child(div, hit_area)
    }

    pub(super) fn child(&self, mut parent: Div, mut child: Div) -> Div {
        let mut out = MaybeUninit::uninit();
        unsafe {
            (self.child)(out.as_mut_ptr(), &mut parent, &mut child);
            out.assume_init()
        }
    }

    pub(super) fn heading(&self, text: &str, size: f32) -> Div {
        self.line(text, size, 700.0, self.colors.text)
    }

    pub(super) fn icon_color(&self) -> [u8; 3] {
        self.colors.icon
    }

    fn push_text(&self, parent: &mut Div, text: &str) {
        let text = self.string(text);
        let mut element = MaybeUninit::uninit();
        unsafe {
            (self.string_element)(element.as_mut_ptr(), &text);
            self.push(parent, element.as_mut_ptr());
        }
    }

    unsafe fn push(&self, parent: &mut Div, element: *mut Element) {
        let children = unsafe { parent.0.as_mut_ptr().add(0x40).cast() };
        unsafe { (self.push_element)(children, element) };
    }

    pub(super) fn button(
        &self,
        mut parent: Div,
        name: &'static str,
        label: &str,
        action: u64,
        primary: bool,
    ) -> Div {
        let mut button = MaybeUninit::<Button>::uninit();
        let mut out = MaybeUninit::uninit();
        let label = self.string(label);
        unsafe {
            let raw = button.as_mut_ptr();
            (self.button)(raw, name.as_ptr(), name.len(), &label);
            write(raw.cast(), 0x325, 1u8);
            write(raw.cast(), 0x32c, u8::from(!primary));
            write(raw.cast(), 0x2c0, self.callback(action));
            write(raw.cast(), 0x2c8, &raw const BUTTON_CLICK);
            (self.child_button)(out.as_mut_ptr(), &mut parent, raw);
            out.assume_init()
        }
    }

    pub(super) fn icon_button(
        &self,
        name: &'static str,
        label: &str,
        glyph: &str,
        action: u64,
        color: [u8; 3],
    ) -> Div {
        let mut shell = self.control_shell(24.0, 28.0);
        let overlay = self.control_overlay();
        let native = self.button(overlay, name, label, action, false);
        let glyph = self.line(glyph, if glyph == "×" { 30.0 } else { 26.0 }, 500.0, color);
        self.center_items(&mut shell);
        let shell = self.child(shell, glyph);
        let shell = self.child(shell, native);
        self.control_press(shell, action, None)
    }

    pub(super) fn compact_switch(&self, name: &'static str, checked: bool, action: u64) -> Div {
        let gray = [132, 133, 141];
        let track_color = if checked { BRAND } else { gray };
        let mut track = self.control_shell(44.0, 28.0);
        let mut knob = self.stack(false, 0.0);
        self.center_items(&mut knob);
        unsafe {
            let style = (self.style)(&mut track);
            round(style, 16.0);
            solid_fill(style, hsla(track_color));
            let style = (self.style)(&mut knob);
            round(style, 10.0);
            solid_fill(style, hsla([255, 255, 255]));
            write(style, 0x1e8, pixels(20.0));
            write(style, 0x1f0, pixels(20.0));
            write(style, 0x275, 1u8);
            write(style, 0x1c8, pixels(4.0));
            write(style, 0x1e0, pixels(if checked { 20.0 } else { 4.0 }));
        }
        let mark = self.line(if checked { "✓" } else { "×" }, 14.0, 700.0, track_color);
        let knob = self.child(knob, mark);
        track = self.child(track, knob);
        let overlay = self.control_overlay();
        let native = self.child(overlay, self.switch(name, "", checked, action));
        let track = self.child(track, native);
        self.control_press(track, action, Some(!checked))
    }

    pub(super) fn filter_control(
        &self,
        name: &'static str,
        label: &str,
        icon: &str,
        action: u64,
        option: Option<bool>,
    ) -> Div {
        let mut row = self.card_header();
        unsafe {
            let style = (self.style)(&mut row);
            write(style, 0x1e8, FULL_WIDTH);
            write(style, 0x208, pixels(FILTER_WIDTH));
            write(style, 0x1f0, pixels(option.map_or(FILTER_HEIGHT, |_| 36.0)));
            write(style, 0xf4, 0.0f32);
            write(style, 0x1a0, pixels(12.0));
            write(style, 0x1b0, pixels(12.0));
            write(style, 0x27d, 5u8);
            match option {
                None => {
                    round(style, 8.0);
                    solid_fill(style, hsla(self.colors.filter));
                }
                Some(true) => {
                    round(style, 5.0);
                    solid_fill(style, hsla(self.colors.border));
                }
                Some(false) => {}
            }
        }
        row = self.child(row, self.description(label));
        if !icon.is_empty() {
            row = self.child(row, self.line(icon, 18.0, 500.0, self.colors.text));
        }
        let overlay = self.control_overlay();
        let control = self.button(overlay, name, label, action, false);
        row = self.child(row, control);
        self.control_press(row, action, None)
    }

    pub(super) fn dropdown_anchor(&self, trigger: Div) -> Div {
        let mut anchor = self.stack(true, 0.0);
        unsafe {
            let style = (self.style)(&mut anchor);
            write(style, 0x1e8, pixels(FILTER_WIDTH));
            write(style, 0x1f0, pixels(FILTER_HEIGHT));
            write(style, 0xf4, 0.0f32); // Preserve the selector width in the row.
        }
        self.child(anchor, trigger)
    }

    pub(super) fn accent_menu(&self, mut content: Div) -> Div {
        // Reuse the checked filter popup surface and its trigger anchor.
        let mut popup = self.filter_menu();
        unsafe {
            let style = (self.style)(&mut content);
            // The page viewport centers its child. Give the list an explicit
            // width so percentage-sized options fill it instead of shrinking
            // to their text, and retain all rows beyond the scroll boundary.
            write(style, 0x1e8, FULL_WIDTH);
            write(style, 0xf4, 0.0f32);
        }
        let mut viewport = self.scroll_page(content, "flarecord-macchiato-accents");
        unsafe {
            let style = (self.style)(&mut viewport);
            write(style, 0x1f0, pixels(216.0));
            write(style, 0xf4, 0.0f32);
            self.listen_press(&mut popup, &MENU_PRESS);
        }
        popup = self.child(popup, viewport);
        popup
    }

    pub(super) fn filter_menu(&self) -> Div {
        let mut menu = self.stack(true, 0.0);
        unsafe {
            let style = (self.style)(&mut menu);
            write(style, 0x275, 1u8);
            write(style, 0x1c8, pixels(FILTER_HEIGHT + 4.0));
            write(style, 0x1e0, pixels(0.0));
            write(style, 0x1e8, FULL_WIDTH);
            write(style, 0x208, pixels(FILTER_WIDTH));
            for offset in [0x198, 0x1a0, 0x1a8, 0x1b0] {
                write(style, offset, pixels(4.0));
            }
            round(style, 8.0);
            for offset in [0x110, 0x118, 0x120, 0x128] {
                write(style, offset, pixels(1.0));
            }
            write(style, 0x250, 1u32);
            write(style, 0x254, hsla(self.colors.border));
            solid_fill(style, hsla(self.colors.card));
        }
        menu
    }

    pub(super) fn dismiss_filter_on_press(&self, shell: &mut Div) {
        // Handled option and trigger presses stop before this listener.
        unsafe { self.listen_press(shell, &FILTER_OUTSIDE_PRESS) };
    }

    fn control_shell(&self, width: f32, height: f32) -> Div {
        let mut div = self.stack(false, 0.0);
        unsafe {
            let style = (self.style)(&mut div);
            write(style, 0x1e8, pixels(width));
            write(style, 0x1f0, pixels(height));
            write(style, 0x270, 2u8);
            write(style, 0x271, 2u8);
            write(style, 0x27d, 5u8);
        }
        div
    }

    fn center_items(&self, div: &mut Div) {
        unsafe {
            let style = (self.style)(div);
            write(style, 0x279, 4u8);
            write(style, 0x27c, 4u8);
        }
    }

    fn control_overlay(&self) -> Div {
        let mut overlay = self.full_layer();
        self.center_items(&mut overlay);
        unsafe {
            let style = (self.style)(&mut overlay);
            // Retain the native focusable control while painting a compact face.
            write(style, 0x100, 1u32);
            write(style, 0x104, 0.001f32);
        }
        overlay
    }

    pub(super) fn switch(
        &self,
        name: &'static str,
        label: &str,
        checked: bool,
        action: u64,
    ) -> Div {
        let mut switch = MaybeUninit::<Switch>::uninit();
        let mut out = MaybeUninit::uninit();
        unsafe {
            let raw = switch.as_mut_ptr();
            (self.new_switch)(raw, name.as_ptr(), name.len(), u8::from(checked));
            write(raw.cast(), 0x98, self.string(label));
            write(raw.cast(), 0x240, self.callback(action));
            write(raw.cast(), 0x248, &raw const SWITCH_CLICK);
            (self.switch_div)(out.as_mut_ptr(), raw);
            out.assume_init()
        }
    }

    pub(super) fn finish(&self, mut page: Div, output: *mut c_void) -> *mut c_void {
        unsafe { (self.finish)(output, &mut page) }
    }

    fn string(&self, text: &str) -> StaticText {
        // Phoenix consumes this Arc<str> and frees it with its own allocator.
        let bytes = unsafe { (self.allocate)(8, (16 + text.len()).next_multiple_of(8)) };
        unsafe {
            bytes.cast::<[usize; 2]>().write([1, 1]);
            ptr::copy_nonoverlapping(text.as_ptr(), bytes.add(16), text.len());
        }
        StaticText {
            tag: 0x19,
            data: bytes,
            len: text.len(),
        }
    }

    unsafe fn callback(&self, action: u64) -> *mut u8 {
        let bytes = unsafe { (self.allocate)(8, 24) };
        unsafe { bytes.cast::<[u64; 3]>().write([1, 1, action]) };
        bytes
    }
}

unsafe fn solid_fill(style: *mut u8, color: [f32; 4]) {
    unsafe {
        write(style, 0x150, 0u64);
        write(style, 0x158, color);
        write(style, 0x168, [0u64; 6]);
    }
}

fn pixels(value: f32) -> u64 {
    u64::from(value.to_bits()) << 32
}

unsafe fn write<T>(base: *mut u8, offset: usize, value: T) {
    unsafe { base.add(offset).cast::<T>().write_unaligned(value) }
}

fn fraction(value: f32) -> u64 {
    pixels(value) | 2
}

fn hsla(rgb: [u8; 3]) -> [f32; 4] {
    let [r, g, b] = rgb.map(|channel| f32::from(channel) / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let lightness = (max + min) / 2.0;
    let (hue, saturation) = if delta == 0.0 {
        (0.0, 0.0)
    } else {
        let sector = if max == r {
            ((g - b) / delta).rem_euclid(6.0)
        } else if max == g {
            (b - r) / delta + 2.0
        } else {
            (r - g) / delta + 4.0
        };
        (sector / 6.0, delta / (1.0 - (2.0 * lightness - 1.0).abs()))
    };
    [hue, saturation, lightness, 1.0]
}

unsafe fn round(style: *mut u8, radius: f32) {
    for offset in [0x130, 0x138, 0x140, 0x148] {
        unsafe { write(style, offset, pixels(radius)) };
    }
}
