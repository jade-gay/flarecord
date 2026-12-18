pub(crate) mod native;

use std::cell::RefCell;
use std::ffi::c_void;
use std::io;
use std::sync::OnceLock;

use self::native::{Div, Native};
use super::{Tab, page};
use crate::addons::{Source, plugins, themes};
use crate::client::NativeBuild;
use crate::live_theme;
use crate::preferences::{BLOCK_TELEMETRY_ID, PluginPreferences, Preferences};
use crate::{
    call_timer, clear_urls, composer_buttons, disable_call_idle, link_replacer,
    message_click_actions, notification_volume, one_ping_per_dm, volume_multiplier,
};

const ACCENT_DISMISS: u64 = u64::MAX - 2;
const FILTER_DISMISS: u64 = u64::MAX;
static NATIVE: OnceLock<Native> = OnceLock::new();
static DIALOG_COLOR: OnceLock<[u8; 3]> = OnceLock::new();
static USES_SAVED_THEME: OnceLock<bool> = OnceLock::new();

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum PluginFilter {
    #[default]
    All,
    Enabled,
    Disabled,
}

impl PluginFilter {
    fn label(self) -> &'static str {
        match self {
            Self::All => "Show All",
            Self::Enabled => "Show Enabled",
            Self::Disabled => "Show Disabled",
        }
    }

    fn shows(self, enabled: bool) -> bool {
        match self {
            Self::All => true,
            Self::Enabled => enabled,
            Self::Disabled => !enabled,
        }
    }

    fn scroll_id(self) -> &'static str {
        match self {
            Self::All => "flarecord-plugins-all",
            Self::Enabled => "flarecord-plugins-enabled",
            Self::Disabled => "flarecord-plugins-disabled",
        }
    }
}

#[derive(Clone)]
enum Action {
    ToggleAccentMenu,
    Accent(crate::preferences::MacchiatoAccent),
    ToggleFilterMenu,
    Filter(PluginFilter),
    Details(Option<String>),
    SelectTheme(String),
    MixTheme(String),
    OpenThemesFolder,
    ReloadThemes,
    RefreshUpdates,
    DownloadUpdate,
    ShowChangelog,
    EnablePlugin(String),
    PluginOption(String, String),
    RunPlugin(String),
    SaveReplacementSite,
}

#[derive(Default)]
struct CatalogState {
    next_action: u64,
    actions: Vec<(u64, Action)>,
    dialog_actions: Vec<(u64, Action)>,
    rendering_dialog: bool,
    control_names: [Vec<&'static str>; 2],
    details: Option<(Tab, String)>,
    volume: Option<f32>,
    refill_site: bool,
    filter: PluginFilter,
    filter_menu_open: bool,
    accent_menu_open: bool,
    message: Option<(Tab, String)>,
}

struct Entry {
    id: String,
    name: String,
    content: io::Result<Content>,
}

enum Content {
    Plugin(plugins::Plugin),
    Theme,
}

impl Entry {
    fn built_in_plugins() -> impl Iterator<Item = Self> {
        [
            (composer_buttons::ID, plugins::composer()),
            (BLOCK_TELEMETRY_ID, plugins::telemetry()),
            (one_ping_per_dm::ID, plugins::one_ping_per_dm()),
            (notification_volume::ID, plugins::notification_volume()),
            (volume_multiplier::ID, plugins::volume_multiplier()),
            (message_click_actions::ID, plugins::message_click_actions()),
            (disable_call_idle::ID, plugins::disable_call_idle()),
            (clear_urls::ID, plugins::clear_urls()),
        ]
        .into_iter()
        .chain(link_replacer::installed().then(|| (link_replacer::ID, plugins::link_replacer())))
        .chain(call_timer::installed().then(|| (call_timer::ID, plugins::call_timer())))
        .map(|(id, plugin)| Self {
            id: id.into(),
            name: plugin.name.clone(),
            content: Ok(Content::Plugin(plugin)),
        })
    }

    fn new(tab: Tab, source: Source) -> Self {
        let content = source.text.and_then(|text| match tab {
            Tab::Plugins => plugins::inspect(&text).map(Content::Plugin),
            Tab::Themes => themes::parse(&text).map(|_| Content::Theme),
            Tab::Updater => unreachable!("updater has no add-ons"),
        });
        let name = match &content {
            Ok(Content::Plugin(plugin)) => plugin.name.clone(),
            _ => source.name,
        };
        Self {
            id: source.id,
            name,
            content,
        }
    }
}

thread_local! {
    static STATE: RefCell<CatalogState> = RefCell::new(CatalogState::default());
}

pub(super) fn prepare(
    base: usize,
    build: NativeBuild,
    saved_theme: bool,
    background: Option<[u8; 3]>,
    dialog_color: Option<[u8; 3]>,
) {
    NATIVE.get_or_init(|| Native::new(base, build, background));
    USES_SAVED_THEME.get_or_init(|| saved_theme);
    DIALOG_COLOR.get_or_init(|| dialog_color.unwrap_or([38, 42, 46]));
}

pub(super) fn render(output: *mut c_void, tab: Tab) -> *mut c_void {
    STATE.with_borrow_mut(|state| {
        let native = NATIVE.get().expect("installed add-on renderer");
        let updated =
            live_theme::catalog_colors().map(|(background, _)| native.with_background(background));
        let native = updated.as_ref().unwrap_or(native);
        state.actions.clear();
        if tab == Tab::Updater {
            let content = updater_page(native, state);
            return native.finish(native.scroll_page(content, "flarecord-updater"), output);
        }
        let scroll_id = match tab {
            Tab::Plugins => state.filter.scroll_id(),
            Tab::Themes => "flarecord-themes",
            Tab::Updater => unreachable!(),
        };
        let mut content = native.child(native.page(), toolbar(native, state, tab));

        let result = Preferences::load().and_then(|prefs| {
            let sources = match tab {
                Tab::Plugins => plugins::sources(),
                Tab::Themes => themes::sources(),
                Tab::Updater => unreachable!(),
            }?;
            Ok((prefs, sources))
        });
        let (prefs, sources) = match result {
            Ok(data) => data,
            Err(error) => {
                content = native.child(
                    content,
                    native.description(&format!("Could not load add-ons. {error}")),
                );
                return native.finish(native.scroll_page(content, scroll_id), output);
            }
        };
        let entries = (tab == Tab::Plugins)
            .then(Entry::built_in_plugins)
            .into_iter()
            .flatten()
            .chain(sources.into_iter().map(|source| Entry::new(tab, source)));
        let mut listing = native.stack(true, 16.0);
        if tab == Tab::Plugins {
            let (name, action) = register(state, Action::ToggleFilterMenu);
            let icon = if state.filter_menu_open { "⌃" } else { "⌄" };
            let trigger = native.filter_control(name, state.filter.label(), icon, action, None);
            listing = native.child(listing, trigger);
            listing = native.child(listing, native.heading("Plugins", 15.0));
        }
        if state.details.is_none()
            && let Some((_, message)) = state.message.as_ref().filter(|(from, _)| *from == tab)
        {
            listing = native.child(listing, native.description(message));
        }

        let filter = state.filter;
        let mut visible = entries
            .filter(|entry| tab != Tab::Plugins || filter.shows(plugin_enabled(&prefs, &entry.id)))
            .peekable();

        if visible.peek().is_none() {
            listing = native.child(listing, native.description("No plugins match this filter."));
        } else {
            let mut grid = native.card_grid();
            for entry in visible {
                grid = native.child(grid, card(native, state, &entry, &prefs));
            }
            listing = native.child(listing, grid);
        }

        let menu_open = tab == Tab::Plugins && state.filter_menu_open;
        if menu_open {
            // Paint the menu above the listing while keeping it anchored to the trigger.
            listing = native.child(listing, filter_menu(native, state));
        }
        let mut shell = native.scroll_page(native.child(content, listing), scroll_id);
        if menu_open {
            native.dismiss_filter_on_press(&mut shell);
        }
        native.finish(shell, output)
    })
}

fn updater_page(native: &Native, state: &mut CatalogState) -> Div {
    let view = crate::updater::view();
    let mut content = native.page();
    content = native.child(content, native.heading("Updater", 20.0));
    let mut card = native.card();
    card = native.child(card, native.heading("Flarecord updates", 16.0));
    card = native.child(card, native.description(&view.message));
    card = native.child(
        card,
        native.description(
            "Checks GitHub releases every 30 minutes. Installing an update restarts Discord.",
        ),
    );
    let mut controls = native.card_grid();
    controls = button(
        native,
        state,
        controls,
        "View update log",
        Action::ShowChangelog,
    );
    if !view.busy {
        controls = button(native, state, controls, "Refresh", Action::RefreshUpdates);
    }
    if view.can_update {
        controls = button(
            native,
            state,
            controls,
            "Download and install update",
            Action::DownloadUpdate,
        );
    }
    card = native.child(card, controls);
    if let Some((_, message)) = state
        .message
        .as_ref()
        .filter(|(tab, _)| *tab == Tab::Updater)
    {
        card = native.child(card, native.description(message));
    }
    content = native.child(content, card);
    content
}

fn toolbar(native: &Native, state: &mut CatalogState, tab: Tab) -> Div {
    let mut toolbar = native.stack(true, 8.0);
    match tab {
        Tab::Updater => unreachable!(),
        Tab::Plugins => {
            let mut info = native.card();
            info = native.child(info, native.heading("Plugin Management", 15.0));
            info = native.child(
                info,
                native.description("Click the gear to see information and settings for a plugin."),
            );
            toolbar = native.child(toolbar, info);
            native.child(toolbar, native.heading("Filters", 16.0))
        }
        Tab::Themes => {
            let mut info = native.card();
            info = native.child(info, native.heading("Theme Management", 15.0));
            info = native.child(
                info,
                native.description(
                    "Add .theme.css files to your themes folder, then load them here.",
                ),
            );
            let mut controls = native.card_grid();
            controls = button(
                native,
                state,
                controls,
                "Open Themes Folder",
                Action::OpenThemesFolder,
            );
            controls = button(
                native,
                state,
                controls,
                "Load Missing Themes",
                Action::ReloadThemes,
            );
            info = native.child(info, controls);
            toolbar = native.child(toolbar, info);
            toolbar = native.child(toolbar, native.heading("Local Themes", 16.0));
            if live_theme::installed() {
                toolbar
            } else {
                let note = if USES_SAVED_THEME.get() == Some(&false) {
                    "Launch with --saved-theme to apply the selected theme."
                } else {
                    "Theme changes apply the next time you launch Discord."
                };
                native.child(toolbar, native.description(note))
            }
        }
    }
}

fn filter_menu(native: &Native, state: &mut CatalogState) -> Div {
    let mut menu = native.filter_menu();
    for filter in [
        PluginFilter::All,
        PluginFilter::Enabled,
        PluginFilter::Disabled,
    ] {
        let (name, action) = register(state, Action::Filter(filter));
        let selected = filter == state.filter;
        let icon = if selected { "✓" } else { "" };
        let option = native.filter_control(name, filter.label(), icon, action, Some(selected));
        menu = native.child(menu, option);
    }
    menu
}

fn plugin_enabled(prefs: &Preferences, id: &str) -> bool {
    prefs.plugins.get(id).is_some_and(|plugin| plugin.enabled)
}

fn card(native: &Native, state: &mut CatalogState, entry: &Entry, prefs: &Preferences) -> Div {
    let mut card = native.tile();
    let mut heading = native.card_header();
    heading = native.child(heading, native.heading(&entry.name, 15.0));
    let summary = match &entry.content {
        Ok(content) => {
            let (name, action) = register(state, Action::Details(Some(entry.id.clone())));
            let gear = native.icon_button(name, "Settings", "⚙︎", action, native.icon_color());
            let mut actions = native.child(native.card_header(), gear);
            let (active, toggle) = match content {
                Content::Plugin(_) => (
                    plugin_enabled(prefs, &entry.id),
                    Action::EnablePlugin(entry.id.clone()),
                ),
                Content::Theme => (
                    prefs.theme.as_ref() == Some(&entry.id),
                    Action::SelectTheme(entry.id.clone()),
                ),
            };
            let (name, action) = register(state, toggle);
            actions = native.child(actions, native.compact_switch(name, active, action));
            heading = native.child(heading, actions);

            match content {
                Content::Plugin(plugin) => native.description(&plugin.description),
                Content::Theme => {
                    native.description("Changes Discord’s backgrounds and dialog colors.")
                }
            }
        }
        Err(error) => native.description(&error.to_string()),
    };
    card = native.child(card, heading);
    native.child(card, summary)
}

pub(super) fn clear_dialog() {
    STATE.with_borrow_mut(|state| {
        state.accent_menu_open = false;
        state.details = None;
        state.volume = None;
        state.dialog_actions.clear();
        state.filter_menu_open = false;
    });
}

fn close_dialog(window: *mut c_void, app: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        if crate::changelog::visible(window) {
            crate::changelog::dismiss(window, app);
        } else if page::active_tab(window, app).is_some() {
            clear_dialog();
            page::refresh(window, app);
        }
    });
}

pub(super) fn render_dialog(
    output: *mut c_void,
    tab: Tab,
    window: *mut c_void,
    app: *mut c_void,
) -> Option<u64> {
    STATE.with_borrow_mut(|state| {
        let (_, id) = state.details.clone().filter(|(opened, _)| *opened == tab)?;
        let native = NATIVE.get().expect("installed add-on renderer");
        let loaded = Preferences::load().and_then(|prefs| {
            if tab == Tab::Plugins
                && let Some(entry) = Entry::built_in_plugins()
                    .into_iter()
                    .find(|entry| entry.id == id)
            {
                return Ok((prefs, entry));
            }
            let sources = match tab {
                Tab::Plugins => plugins::sources(),
                Tab::Themes => themes::sources(),
                Tab::Updater => unreachable!(),
            }?;
            let source = sources
                .into_iter()
                .find(|source| source.id == id)
                .ok_or_else(|| io::Error::other("The add-on file is missing."))?;
            Ok((prefs, Entry::new(tab, source)))
        });
        state.dialog_actions.clear();
        state.rendering_dialog = true;
        let color = live_theme::catalog_colors().map_or_else(
            || *DIALOG_COLOR.get().expect("installed add-on colors"),
            |(_, modal)| modal.unwrap_or([38, 42, 46]),
        );
        let ink = native::foreground(color);
        let mut body = native.stack(true, 18.0);
        let (name, close) = register(state, Action::Details(None));
        let title = match &loaded {
            Ok((_, entry)) => entry.name.as_str(),
            Err(_) => "Add-on Settings",
        };
        let heading = native.child(native.card_header(), native.line(title, 20.0, 700.0, ink));
        let heading = native.child(heading, native.icon_button(name, "Close", "×", close, ink));
        body = native.child(body, heading);
        body = match loaded {
            Ok((prefs, entry)) => {
                if let Ok(Content::Plugin(plugin)) = &entry.content {
                    body = native.child(body, native.line(&plugin.description, 14.0, 400.0, ink));
                    if let Some(author) = &plugin.author {
                        let attribution = native.stack(true, 8.0);
                        let attribution =
                            native.child(attribution, native.line("Authors", 20.0, 700.0, ink));
                        let attribution =
                            native.child(attribution, native.line(author, 14.0, 400.0, ink));
                        body = native.child(body, attribution);
                    }
                }
                body = native.child(body, native.line("Settings", 20.0, 700.0, ink));
                if entry.id == notification_volume::ID {
                    volume_options(native, state, body, &prefs, ink, app)
                } else if entry.id == volume_multiplier::ID {
                    multiplier_options(native, state, body, &prefs, ink, app)
                } else if entry.id == link_replacer::ID {
                    body = native.child(body, native.line("Custom site", 16.0, 600.0, ink));
                    let selected = prefs
                        .plugins
                        .get(link_replacer::ID)
                        .and_then(|plugin| plugin.replacement_site.as_deref())
                        .unwrap_or(link_replacer::DEFAULT_SITE);
                    let initial = std::mem::take(&mut state.refill_site).then_some(selected);
                    if let Some(input) = native.site_input(app, window, initial) {
                        body = native.child(body, input);
                        body = native.child(
                            body,
                            native.line(
                                "x.com links keep the rest of their address.",
                                14.0,
                                400.0,
                                ink,
                            ),
                        );
                        button(native, state, body, "Save", Action::SaveReplacementSite)
                    } else {
                        native.child(
                            body,
                            native.description("The custom site field could not initialize."),
                        )
                    }
                } else {
                    options(native, state, body, &entry, &prefs, ink)
                }
            }
            Err(error) => native.child(body, native.line(&error.to_string(), 14.0, 400.0, ink)),
        };
        if let Some((_, message)) = state.message.as_ref().filter(|(from, _)| *from == tab) {
            body = native.child(body, native.line(message, 14.0, 400.0, ink));
        }
        state.rendering_dialog = false;
        native.addon_overlay(output, body, color, state.accent_menu_open);
        Some(if state.accent_menu_open {
            ACCENT_DISMISS
        } else {
            close
        })
    })
}

pub(super) fn render_changelog(
    output: *mut c_void,
    window: *mut c_void,
    app: *mut c_void,
    underlying: bool,
) {
    let native = NATIVE.get().expect("installed update log renderer");
    let color = live_theme::catalog_colors().map_or_else(
        || *DIALOG_COLOR.get().expect("installed dialog palette"),
        |(_, modal)| modal.unwrap_or([38, 42, 46]),
    );
    let ink = native::foreground(color);
    let mut body = native.stack(true, 14.0);
    let heading = native.child(
        native.card_header(),
        native.line("Flarecord — What’s new", 20.0, 700.0, ink),
    );
    let heading = native.child(
        heading,
        native.icon_button(
            "flarecord-log-close",
            "Close",
            "×",
            crate::changelog::CLOSE,
            ink,
        ),
    );
    body = native.child(body, heading);
    body = native.child(
        body,
        native.line(
            &format!("Version {}", crate::changelog::VERSION),
            14.0,
            400.0,
            ink,
        ),
    );
    for line in crate::changelog::notes()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let text = if let Some(heading) = line.strip_prefix("### ") {
            native.line(heading, 16.0, 700.0, ink)
        } else {
            let text = line
                .strip_prefix("- ")
                .map_or_else(|| line.to_owned(), |item| format!("• {item}"));
            native.line(&text, 14.0, 400.0, ink)
        };
        body = native.child(body, text);
    }
    if let Some(error) = crate::changelog::error() {
        body = native.child(body, native.line(&error, 14.0, 400.0, ink));
    }
    body = native.button(
        body,
        "flarecord-log-dismiss",
        "Got it",
        crate::changelog::CLOSE,
        true,
    );
    if underlying {
        native.overlay(output, body, color);
    } else {
        native.modal_element(output, body, color);
    }
    native.register_escape(window, app, crate::changelog::CLOSE);
}

fn volume_options(
    native: &Native,
    state: &mut CatalogState,
    mut panel: Div,
    prefs: &Preferences,
    ink: [u8; 3],
    app: *mut c_void,
) -> Div {
    let saved = notification_volume::volume(prefs.plugins.get(notification_volume::ID));
    let mut error = None;
    let slider = native.settings_slider(app, false, |value| {
        let changed = value.is_finite() && state.volume.is_some_and(|previous| value != previous);
        let value = (value.clamp(0.0, notification_volume::DEFAULT) * 100.0).round() / 100.0;
        let volume = if changed && value != saved {
            match notification_volume::update(|plugin| plugin.notification_volume = Some(value)) {
                Ok(()) => value,
                Err(failure) => {
                    error = Some(failure.to_string());
                    saved
                }
            }
        } else {
            saved
        };
        state.volume = Some(volume);
        volume
    });
    let Some((slider, volume)) = slider else {
        return native.child(
            panel,
            native.description("Notification volume is unavailable."),
        );
    };
    let label = format!("Notification volume · {volume:.2}%");
    panel = native.child(panel, native.line(&label, 16.0, 600.0, ink));
    panel = native.child(panel, slider);
    if let Some(error) = error {
        panel = native.child(panel, native.line(&error, 14.0, 400.0, ink));
    }
    panel
}

fn multiplier_options(
    native: &Native,
    state: &mut CatalogState,
    mut panel: Div,
    prefs: &Preferences,
    ink: [u8; 3],
    app: *mut c_void,
) -> Div {
    let saved = volume_multiplier::multiplier(prefs.plugins.get(volume_multiplier::ID));
    let mut error = None;
    let slider = native.settings_slider(app, true, |value| {
        let changed = value.is_finite() && state.volume.is_some_and(|previous| value != previous);
        let value = volume_multiplier::normalize(value);
        let selected = if changed && value != saved {
            match volume_multiplier::update(|plugin| plugin.volume_multiplier = Some(value)) {
                Ok(()) => value,
                Err(failure) => {
                    error = Some(failure.to_string());
                    saved
                }
            }
        } else {
            saved
        };
        state.volume = Some(selected);
        selected
    });
    let Some((slider, selected)) = slider else {
        return native.child(
            panel,
            native.description("Volume multiplier is unavailable."),
        );
    };
    panel = native.child(
        panel,
        native.line(
            &format!("Volume multiplier · {selected:.1}×"),
            16.0,
            600.0,
            ink,
        ),
    );
    panel = native.child(panel, slider);
    panel = native.child(
        panel,
        native.description(&format!(
            "Maximum user and stream volume: {:.0}%. Applies when enabled.",
            selected * 200.0
        )),
    );
    if let Some(error) = error {
        panel = native.child(panel, native.line(&error, 14.0, 400.0, ink));
    }
    panel
}

pub(super) fn register_escape(window: *mut c_void, app: *mut c_void, tab: Tab, close: Option<u64>) {
    let Some(close) = close.or_else(|| {
        (tab == Tab::Plugins && STATE.with_borrow(|state| state.filter_menu_open))
            .then_some(FILTER_DISMISS)
    }) else {
        return;
    };
    NATIVE
        .get()
        .expect("installed add-on renderer")
        .register_escape(window, app, close);
}

fn options(
    native: &Native,
    state: &mut CatalogState,
    mut panel: Div,
    entry: &Entry,
    prefs: &Preferences,
    ink: [u8; 3],
) -> Div {
    match &entry.content {
        Ok(Content::Plugin(plugin)) => {
            let saved = prefs.plugins.get(&entry.id);
            for (key, option) in &plugin.settings {
                let checked = saved
                    .and_then(|prefs| prefs.options.get(key).copied())
                    .unwrap_or(option.default);
                let (name, action) =
                    register(state, Action::PluginOption(entry.id.clone(), key.clone()));
                let row = native.child(
                    native.card_header(),
                    native.line(&option.label, 16.0, 600.0, ink),
                );
                let row = native.child(row, native.compact_switch(name, checked, action));
                panel = native.child(panel, row);
            }
            if let Some(action) = &plugin.action
                && plugin_enabled(prefs, &entry.id)
            {
                let row = native.stack(false, 8.0);
                let row = button(
                    native,
                    state,
                    row,
                    &action.label,
                    Action::RunPlugin(entry.id.clone()),
                );
                panel = native.child(panel, row);
            }
            panel
        }
        Ok(Content::Theme) => {
            let muted = prefs.muted_themes.get(&entry.id).copied().unwrap_or(false);
            let (name, action) = register(state, Action::MixTheme(entry.id.clone()));
            let row = native.child(
                native.card_header(),
                native.line("Mix with Discord’s colors", 16.0, 600.0, ink),
            );
            let row = native.child(row, native.compact_switch(name, muted, action));
            panel = native.child(panel, row);
            if entry.id == themes::MACCHIATO_ID {
                panel = accent_options(native, state, panel, prefs, ink);
            }
            panel
        }
        Err(error) => native.child(panel, native.description(&error.to_string())),
    }
}

fn accent_options(
    native: &Native,
    state: &mut CatalogState,
    mut panel: Div,
    prefs: &Preferences,
    ink: [u8; 3],
) -> Div {
    let native = native.with_background(Some(
        live_theme::catalog_colors()
            .and_then(|(_, modal)| modal)
            .unwrap_or(*DIALOG_COLOR.get().expect("installed add-on colors")),
    ));
    let (name, action) = register(state, Action::ToggleAccentMenu);
    let row = native.child(
        native.card_header(),
        native.line("Accent color", 16.0, 600.0, ink),
    );
    let trigger = native.filter_control(
        name,
        prefs.macchiato_accent.label(),
        if state.accent_menu_open { "⌃" } else { "⌄" },
        action,
        None,
    );
    let mut dropdown = native.dropdown_anchor(trigger);
    if state.accent_menu_open {
        let mut menu = native.stack(true, 0.0);
        for accent in crate::preferences::MacchiatoAccent::ALL {
            let selected = accent == prefs.macchiato_accent;
            let (name, action) = register(state, Action::Accent(accent));
            menu = native.child(
                menu,
                native.filter_control(
                    name,
                    accent.label(),
                    if selected { "✓" } else { "" },
                    action,
                    Some(selected),
                ),
            );
        }
        dropdown = native.child(dropdown, native.accent_menu(menu));
        native.dismiss_filter_on_press(&mut panel);
    }
    // The menu is absolutely positioned inside the trigger's anchor, so it
    // paints above the dialog without contributing to the dialog's height.
    native.child(panel, native.child(row, dropdown))
}

fn button(native: &Native, state: &mut CatalogState, div: Div, label: &str, action: Action) -> Div {
    let (name, action) = register(state, action);
    native.button(div, name, label, action, false)
}

fn register(state: &mut CatalogState, action: Action) -> (&'static str, u64) {
    let layer = usize::from(state.rendering_dialog);
    let actions = if state.rendering_dialog {
        &mut state.dialog_actions
    } else {
        &mut state.actions
    };
    let index = actions.len();
    let names = &mut state.control_names[layer];
    if index == names.len() {
        // Native controls borrow these names. Keep one per control position
        // across redraws, with separate names for the catalog and dialog.
        names.push(format!("flarecord-control-{layer}-{index}").leak());
    }
    let id = state.next_action;
    state.next_action += 1;
    actions.push((id, action));
    (names[index], id)
}

fn dispatch(id: u64, checked: Option<bool>, window: *mut c_void, app: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        if id == crate::changelog::CLOSE {
            crate::changelog::dismiss(window, app);
            return;
        }
        let Some(tab) = page::active_tab(window, app) else {
            return;
        };
        if id == ACCENT_DISMISS {
            STATE.with_borrow_mut(|state| state.accent_menu_open = false);
            page::refresh(window, app);
            return;
        }
        if id == FILTER_DISMISS {
            if STATE.with_borrow_mut(|state| std::mem::take(&mut state.accent_menu_open)) {
                page::refresh(window, app);
                return;
            }
            if tab == Tab::Plugins
                && STATE.with_borrow_mut(|state| std::mem::take(&mut state.filter_menu_open))
            {
                page::refresh(window, app);
            }
            return;
        }
        let Some(action) = STATE.with_borrow(|state| {
            let actions = if state.details.is_some() {
                &state.dialog_actions
            } else {
                &state.actions
            };
            actions
                .iter()
                .find(|(registered, _)| *registered == id)
                .map(|(_, action)| action.clone())
        }) else {
            return;
        };

        if !matches!(action, Action::ToggleAccentMenu) {
            STATE.with_borrow_mut(|state| state.accent_menu_open = false);
        }
        if !matches!(action, Action::ToggleFilterMenu | Action::Filter(_)) {
            STATE.with_borrow_mut(|state| state.filter_menu_open = false);
        }
        let message =
            apply(tab, action, checked, app).unwrap_or_else(|error| Some(error.to_string()));
        STATE.with_borrow_mut(|state| state.message = message.map(|message| (tab, message)));
        page::refresh(window, app);
    });
}

fn update_theme(
    app: *mut c_void,
    edit: impl FnOnce(&mut Preferences),
) -> io::Result<Option<String>> {
    if !live_theme::installed() {
        Preferences::update(edit)?;
        return Ok(Some("Theme settings saved for the next launch.".into()));
    }
    let change = Preferences::try_update(|prefs| {
        edit(prefs);
        // This callback receives the current window's live GPUI App on its UI thread.
        unsafe { live_theme::Change::prepare(app, prefs) }
    })?;
    unsafe { change.publish(app) };
    Ok(None)
}

fn update_plugin(
    app: *mut c_void,
    id: String,
    edit: impl FnOnce(&mut PluginPreferences),
) -> io::Result<()> {
    if id == composer_buttons::ID {
        // The live App belongs to this catalog event on the GPUI thread.
        unsafe { composer_buttons::update(app, edit) }
    } else if id == one_ping_per_dm::ID {
        one_ping_per_dm::update(edit)
    } else if id == link_replacer::ID {
        link_replacer::update(edit)
    } else if id == clear_urls::ID {
        clear_urls::update(edit)
    } else if id == message_click_actions::ID {
        unsafe { message_click_actions::update(app, edit) }
    } else if id == notification_volume::ID {
        notification_volume::update(edit)
    } else if id == volume_multiplier::ID {
        volume_multiplier::update(edit)
    } else if id == disable_call_idle::ID {
        disable_call_idle::update(edit)
    } else if id == call_timer::ID {
        unsafe { call_timer::update(app, edit) }
    } else {
        Preferences::update(|prefs| edit(prefs.plugins.entry(id).or_default()))
    }
}

fn apply(
    tab: Tab,
    action: Action,
    checked: Option<bool>,
    app: *mut c_void,
) -> io::Result<Option<String>> {
    match (action, checked) {
        (Action::ToggleAccentMenu, None) => STATE.with_borrow_mut(|state| {
            state.accent_menu_open = !state.accent_menu_open;
        }),
        (Action::Accent(accent), None) => {
            return update_theme(app, |prefs| prefs.macchiato_accent = accent);
        }

        (Action::ToggleFilterMenu, None) => STATE.with_borrow_mut(|state| {
            state.filter_menu_open = !state.filter_menu_open;
        }),
        (Action::Filter(filter), None) => STATE.with_borrow_mut(|state| {
            state.filter = filter;
            state.filter_menu_open = false;
        }),
        (Action::Details(id), None) => STATE.with_borrow_mut(|state| {
            state.details = id.map(|id| (tab, id));
            state.volume = None;
            state.refill_site = true;
        }),
        (Action::SaveReplacementSite, None) => {
            let text = NATIVE
                .get()
                .expect("installed catalog")
                .read_site_input(app)
                .ok_or_else(|| io::Error::other("The custom site field is not ready."))?;
            link_replacer::update(|plugin| plugin.replacement_site = Some(text))?;
            return Ok(Some("Custom site saved.".into()));
        }
        (Action::SelectTheme(id), Some(enabled)) => {
            return update_theme(app, |prefs| {
                if enabled {
                    prefs.theme = Some(id);
                } else if prefs.theme.as_ref() == Some(&id) {
                    prefs.theme = None;
                }
            });
        }
        (Action::MixTheme(id), Some(muted)) => {
            return update_theme(app, |prefs| {
                prefs.muted_themes.insert(id, muted);
            });
        }
        (Action::ShowChangelog, None) => crate::changelog::show(app),
        (Action::RefreshUpdates, None) => crate::updater::refresh(),
        (Action::DownloadUpdate, None) => crate::updater::download()?,
        (Action::OpenThemesFolder, None) => {
            themes::open_folder()?;
        }
        (Action::ReloadThemes, None) => {
            // The next render discovers files again. Reapply the saved selection
            // as well so edits to the active theme take effect without toggling it.
            themes::sources()?;
            return update_theme(app, |_| {})
                .map(|message| Some(message.unwrap_or_else(|| "Themes refreshed.".into())));
        }
        (Action::EnablePlugin(id), Some(enabled)) => {
            update_plugin(app, id, |plugin| plugin.enabled = enabled)?;
        }
        (Action::PluginOption(id, key), Some(value)) => {
            update_plugin(app, id, |plugin| {
                plugin.options.insert(key, value);
            })?;
        }
        (Action::RunPlugin(id), None) => {
            let settings = Preferences::load()?;
            let Some(saved) = settings.plugins.get(&id).filter(|prefs| prefs.enabled) else {
                return Ok(None);
            };
            let source = plugins::sources()?
                .into_iter()
                .find(|plugin| plugin.id == id)
                .ok_or_else(|| io::Error::other("plugin file is missing"))?;
            return plugins::run(&source.text?, &saved.options).map(Some);
        }
        _ => return Ok(None),
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_dismiss_ids_do_not_close_the_update_log() {
        assert_ne!(ACCENT_DISMISS, crate::changelog::CLOSE);
        assert_ne!(FILTER_DISMISS, crate::changelog::CLOSE);
        assert_ne!(ACCENT_DISMISS, FILTER_DISMISS);
    }
}
