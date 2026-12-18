#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

mod addons;
mod call_timer;
mod changelog;
mod clear_urls;
mod client;
mod composer_buttons;
mod disable_call_idle;
mod link_replacer;
mod live_theme;
mod message_click_actions;
mod notification_volume;
mod one_ping_per_dm;
mod palette;
mod preferences;
mod settings;
mod telemetry;
mod updater;
mod volume_multiplier;

use std::env;
use std::ffi::{c_int, c_ulong, c_void};
use std::fs::File;
use std::io::{self, Write};
use std::{process, ptr, slice};

use client::{Client, NativeBuild, Palette};
use palette::{BACKGROUND_TOKENS, MODAL_BACKGROUND, apply_colors, is_rgb, recolor_palette};

const AT_PHDR: c_ulong = 3;
const PROT_READ: c_int = 1;
const PROT_WRITE: c_int = 2;
const PROT_EXEC: c_int = 4;

unsafe extern "C" {
    fn getauxval(kind: c_ulong) -> c_ulong;
    fn getpagesize() -> c_int;
    fn mprotect(address: *mut c_void, length: usize, protection: c_int) -> c_int;
}

#[used]
#[unsafe(link_section = ".init_array")]
static INITIALIZE: extern "C" fn() = initialize;

extern "C" fn initialize() {
    // A manual launch applies only to the process the launcher exec'd.
    // An installed launch is identified by the executable's own dependency.
    let requested_pid = env::var("FLARECORD_LAUNCH_PID")
        .ok()
        .and_then(|pid| pid.parse().ok());
    let manual = requested_pid == Some(process::id());
    let theme = if manual {
        let Some(theme) = env::var("FLARECORD_BACKGROUND")
            .ok()
            .filter(|color| color == "--saved-theme" || is_rgb(color.as_bytes()))
        else {
            return;
        };
        theme
    } else {
        "--saved-theme".to_owned()
    };
    let client = File::open("/proc/self/exe").and_then(|file| Client::read(&file));
    let result = match client {
        Ok(client) if manual || client.installed => apply_background(client, &theme, !manual),
        Err(error) if manual => Err(error),
        _ => return,
    };
    if let Err(error) = result {
        let _ = writeln!(io::stderr().lock(), "Flarecord: {error}");
    }
}

type RefreshWindows = unsafe extern "C-unwind" fn(*mut c_void);

fn window_refresh(base: usize, build: NativeBuild) -> io::Result<RefreshWindows> {
    let slot = base + build.offset(0x18b72660, 0x19fcedb8);
    let target = base + build.offset(0x1412bfc0, 0x150e1280);
    // Both callers select a verified native build before reading its RELRO slot.
    unsafe {
        if ptr::with_exposed_provenance::<usize>(slot).read() != target {
            return Err(io::Error::other("unexpected GPUI window refresh target"));
        }
        Ok(ptr::with_exposed_provenance::<RefreshWindows>(slot).read())
    }
}

fn apply_background(client: Client, theme: &str, installed_launch: bool) -> io::Result<()> {
    // The on-disk PT_PHDR gives the link-time address of the same headers
    // whose live address the kernel supplies in the auxiliary vector.
    let headers = unsafe { getauxval(AT_PHDR) } as usize;
    let base = headers
        .checked_sub(client.phdr)
        .ok_or_else(|| io::Error::other("missing Phoenix load address"))?;
    let prefs = match preferences::Preferences::load() {
        Ok(prefs) => prefs,
        Err(error) => {
            let _ = writeln!(io::stderr().lock(), "Flarecord: {error}");
            preferences::Preferences::default()
        }
    };
    let block_telemetry = if installed_launch {
        prefs
            .plugins
            .get(preferences::BLOCK_TELEMETRY_ID)
            .is_some_and(|plugin| plugin.enabled)
    } else {
        env::var_os(preferences::BLOCK_TELEMETRY_ENV).is_some_and(|flag| flag == "1")
    };
    if block_telemetry {
        if let Err(error) = telemetry::install(base, client.build) {
            let _ = writeln!(io::stderr().lock(), "Flarecord: Block Telemetry: {error}");
            process::exit(1);
        }
        if installed_launch {
            // This constructor runs during loader initialization, before
            // Phoenix starts its application and reads the crash report setting.
            unsafe { env::set_var("DISCORD_DESKTOP_CRASH_REPORTS", "0") };
        }
    }
    let settings_preview = installed_launch
        || env::var_os("FLARECORD_SETTINGS_PREVIEW").is_some_and(|flag| flag == "1");
    let native_preview = settings_preview && client.build != NativeBuild::Unknown;
    let link_plugin = prefs.plugins.get(link_replacer::ID);
    let clear_plugin = prefs.plugins.get(clear_urls::ID);
    if (native_preview
        || link_plugin.is_some_and(|plugin| plugin.enabled)
        || clear_plugin.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = link_replacer::install(base, client.build, link_plugin)
    {
        let _ = writeln!(io::stderr().lock(), "Flarecord: LinkReplacer: {error}");
    }
    if link_replacer::installed() {
        clear_urls::initialize(clear_plugin);
    }
    let palette = client
        .palette
        .and_then(|palette| paint_theme(base, palette, theme, &prefs));
    if let Err(error) = &palette {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: startup theme skipped: {error}"
        );
    }
    let multiplier_plugin = prefs.plugins.get(volume_multiplier::ID);
    if (native_preview || multiplier_plugin.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = volume_multiplier::install(base, client.build, multiplier_plugin)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            volume_multiplier::NAME
        );
    }
    let volume_plugin = prefs.plugins.get(notification_volume::ID);
    if (native_preview || volume_plugin.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = notification_volume::install(base, client.build, volume_plugin)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            notification_volume::NAME
        );
    }
    let composer_plugin = prefs.plugins.get(composer_buttons::ID);
    if (native_preview || composer_plugin.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = composer_buttons::install(base, client.build, composer_plugin)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            composer_buttons::NAME
        );
    }
    let ping_plugin = prefs.plugins.get(one_ping_per_dm::ID);
    if (native_preview || ping_plugin.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = one_ping_per_dm::install(base, client.build, ping_plugin)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            one_ping_per_dm::NAME
        );
    }
    let click_plugin = prefs.plugins.get(message_click_actions::ID);
    if (native_preview || click_plugin.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = message_click_actions::install(base, client.build, click_plugin)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            message_click_actions::NAME
        );
    }
    let idle = prefs.plugins.get(disable_call_idle::ID);
    if (native_preview || idle.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = disable_call_idle::install(base, client.build, idle)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            disable_call_idle::NAME
        );
    }
    let timer = prefs.plugins.get(call_timer::ID);
    if call_timer::supported(client.build)
        && (native_preview || timer.is_some_and(|plugin| plugin.enabled))
        && let Err(error) = call_timer::install(base, client.build, timer)
    {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: {}: {error}",
            call_timer::NAME
        );
    }
    if settings_preview && !native_preview {
        let _ = writeln!(
            io::stderr().lock(),
            "Flarecord: the native Settings preview requires a verified layout for this Phoenix build"
        );
        return Ok(());
    }
    if native_preview && let Ok((original, desired)) = palette {
        let changed_color = |token| {
            palette_color(&desired, token)
                .filter(|color| Some(*color) != palette_color(&original, token))
        };
        let background = BACKGROUND_TOKENS[..MODAL_BACKGROUND]
            .iter()
            .find_map(|&token| changed_color(token));
        let modal = changed_color(BACKGROUND_TOKENS[MODAL_BACKGROUND]);
        let saved_theme = theme == "--saved-theme";
        settings::install_preview(base, client.build, saved_theme, background, modal)?;
        updater::start();
        if let Err(error) = changelog::install(base, client.build, &prefs) {
            let _ = writeln!(io::stderr().lock(), "Flarecord: update log: {error}");
        }
        if saved_theme {
            live_theme::install(base, client.build, original, &desired)?;
        }
    }
    Ok(())
}

fn paint_theme(
    base: usize,
    palette: Palette,
    theme: &str,
    prefs: &preferences::Preferences,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let original = palette.bytes;
    let mut desired = original.clone();
    if theme == "--saved-theme" {
        if let Err(error) = apply_saved_theme(&mut desired, prefs) {
            let _ = writeln!(io::stderr().lock(), "Flarecord: {error}");
            desired.clone_from(&original);
        }
    } else {
        recolor_palette(&mut desired, theme.as_bytes(), true)?;
    }
    let address = base
        .checked_add(palette.address)
        .ok_or_else(|| io::Error::other("invalid mapped Mana address"))?;
    let mapped = ptr::with_exposed_provenance_mut::<u8>(address);
    // The ELF locator checked that this entire file range is in a read-only
    // LOAD, and the kernel's AT_PHDR identifies that executable's mapping.
    if unsafe { slice::from_raw_parts(mapped, original.len()) } != original {
        return Err(io::Error::other(
            "the mapped Mana palette differs from disk",
        ));
    }
    if desired != original {
        let page_size = unsafe { getpagesize() } as usize;
        let start = address / page_size * page_size;
        let end = (address + desired.len()).div_ceil(page_size) * page_size;
        let pages = ptr::with_exposed_provenance_mut(start);
        // The private mapping has no readers yet. The on-disk ELF is untouched.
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
    Ok((original, desired))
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
    // Retired bundled selections use Discord's palette until another theme is selected.
    if active == "builtin/blue-hour" {
        return Ok(());
    }
    let theme = addons::themes::sources()?
        .into_iter()
        .find(|source| source.id == active)
        .ok_or_else(|| io::Error::other("saved theme is missing"))?;
    let colors = addons::themes::colors(&theme, preferences)?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_bundled_theme_keeps_the_stock_palette() {
        let prefs = preferences::Preferences {
            theme: Some("builtin/blue-hour".into()),
            ..Default::default()
        };
        let original = b"unchanged stock palette";
        let mut palette = original.to_vec();
        apply_saved_theme(&mut palette, &prefs).unwrap();
        assert_eq!(palette, original);
    }
}
