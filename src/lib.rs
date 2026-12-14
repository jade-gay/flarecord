#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod addons;
mod composer_buttons;
mod live_theme;
mod palette;
mod preferences;
mod settings;
mod telemetry;

use std::env;
use std::ffi::{c_int, c_ulong, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::{process, ptr, slice};

use palette::{
    BACKGROUND_TOKENS, MODAL_BACKGROUND, PALETTE_OFFSET, PALETTE_SIZE, apply_colors, is_rgb,
    read_palette, recolor_palette,
};

const AT_PHDR: c_ulong = 3;
const PROGRAM_HEADERS_OFFSET: usize = 0x40;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;

unsafe extern "C" {
    fn getauxval(kind: c_ulong) -> c_ulong;
    fn getpagesize() -> c_int;
    fn mprotect(address: *mut c_void, length: usize, protection: c_int) -> c_int;
}

#[used]
#[unsafe(link_section = ".init_array")]
static INITIALIZE: extern "C" fn() = initialize;

extern "C" fn initialize() {
    // The dynamic loader inherits its environment in helpers Phoenix spawns.
    // Apply the theme in the process the launcher exec'd.
    let requested_pid = env::var("FLARECORD_LAUNCH_PID")
        .ok()
        .and_then(|pid| pid.parse().ok());
    if requested_pid != Some(process::id()) {
        return;
    }
    let Some(theme) = env::var("FLARECORD_BACKGROUND")
        .ok()
        .filter(|color| color == "--saved-theme" || is_rgb(color.as_bytes()))
    else {
        return;
    };
    if let Err(error) = apply_background(&theme) {
        let _ = writeln!(io::stderr().lock(), "Flarecord: {error}");
    }
}

fn apply_background(theme: &str) -> io::Result<()> {
    let original = read_palette(&File::open("/proc/self/exe")?)?;
    // The checked build maps its ELF program headers at base + 0x40 and
    // the palette at base + its file offset in the first, read-only LOAD.
    let headers = unsafe { getauxval(AT_PHDR) } as usize;
    let base = headers
        .checked_sub(PROGRAM_HEADERS_OFFSET)
        .ok_or_else(|| io::Error::other("missing Phoenix load address"))?;
    if env::var_os(preferences::BLOCK_TELEMETRY_ENV).is_some_and(|flag| flag == "1")
        && let Err(error) = telemetry::install(base)
    {
        let _ = writeln!(io::stderr().lock(), "Flarecord: Block Telemetry: {error}");
        process::exit(1);
    }
    let mut desired = original.clone();
    let prefs = match preferences::Preferences::load() {
        Ok(prefs) => prefs,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "Flarecord: {error}");
            preferences::Preferences::default()
        }
    };
    if theme == "--saved-theme" {
        if let Err(error) = apply_saved_theme(&mut desired, &prefs) {
            let _ = writeln!(io::stderr().lock(), "Flarecord: {error}");
            desired.clone_from(&original);
        }
    } else {
        recolor_palette(&mut desired, theme.as_bytes(), true)?;
    }

    let address = base + PALETTE_OFFSET as usize;
    let mapped = ptr::with_exposed_provenance_mut::<u8>(address);
    // SAFETY: AT_PHDR locates the main executable, whose on-disk build and
    // palette range were checked above. The slice is only used before writing.
    if unsafe { slice::from_raw_parts(mapped, PALETTE_SIZE) } != original {
        return Err(io::Error::other(
            "the mapped Mana palette differs from disk",
        ));
    }

    let page_size = unsafe { getpagesize() } as usize;
    let start = address / page_size * page_size;
    let end = (address + PALETTE_SIZE).div_ceil(page_size) * page_size;
    let pages = ptr::with_exposed_provenance_mut(start);
    // SAFETY: These pages are in a private read-only data mapping of Phoenix.
    // The constructor runs before Phoenix starts reading its theme.
    if desired != original {
        unsafe {
            if mprotect(pages, end - start, PROT_READ | PROT_WRITE) != 0 {
                return Err(io::Error::last_os_error());
            }
            ptr::copy_nonoverlapping(desired.as_ptr(), mapped, desired.len());
            if mprotect(pages, end - start, PROT_READ) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    let settings_preview =
        env::var_os("FLARECORD_SETTINGS_PREVIEW").is_some_and(|flag| flag == "1");
    let composer_plugin = prefs.plugins.get(composer_buttons::ID);
    if (settings_preview || composer_plugin.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = composer_buttons::install(base, composer_plugin)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            composer_buttons::NAME
        );
    }
    if settings_preview {
        let changed_color = |token| {
            palette_color(&desired, token)
                .filter(|color| Some(*color) != palette_color(&original, token))
        };
        let background = BACKGROUND_TOKENS[..MODAL_BACKGROUND]
            .iter()
            .find_map(|&token| changed_color(token));
        let modal = changed_color(BACKGROUND_TOKENS[MODAL_BACKGROUND]);
        let saved_theme = theme == "--saved-theme";
        settings::install_preview(base, saved_theme, background, modal)?;
        if saved_theme {
            live_theme::install(base, original, &desired)?;
        }
    }
    Ok(())
}

fn palette_color(palette: &[u8], token: &str) -> Option<[u8; 3]> {
    let key = format!("\"{token}\": \"#");
    let offset = palette
        .windows(key.len())
        .position(|bytes| bytes == key.as_bytes())?
        + key.len();
    let rgb = std::str::from_utf8(palette.get(offset..offset + 6)?).ok()?;
    let channel = |index| u8::from_str_radix(rgb.get(index..index + 2)?, 16).ok();
    Some([channel(0)?, channel(2)?, channel(4)?])
}

fn apply_saved_theme(palette: &mut [u8], preferences: &preferences::Preferences) -> io::Result<()> {
    let Some(active) = preferences.theme.as_deref() else {
        return Ok(());
    };
    let theme = addons::themes::sources()?
        .into_iter()
        .find(|source| source.id == active)
        .ok_or_else(|| io::Error::other("saved theme is missing"))?;
    let colors = addons::themes::parse(&theme.text?)?;
    apply_colors(
        palette,
        colors,
        preferences
            .muted_themes
            .get(active)
            .copied()
            .unwrap_or(false),
    )
}
