use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{self, Command, ExitCode};

mod palette;
#[allow(
    dead_code,
    reason = "preference writes are used by the preload library"
)]
mod preferences;

use palette::{PALETTE_OFFSET, PALETTE_SIZE, is_rgb, read_palette, recolor_palette};
use preferences::{BLOCK_TELEMETRY_ENV, BLOCK_TELEMETRY_ID, Preferences};

const USAGE: &str = "Usage:
  flarecord launch <phoenix-executable> <RRGGBB|--saved-theme> [phoenix-arguments...]
  flarecord <phoenix-executable> <new-executable> <RRGGBB>

Launch applies the color at startup using libflarecord.so beside the CLI.
The second form creates a themed copy. Put the copy beside the original.
Supports Discord Phoenix 2.0.101321 on Linux x86-64.";

fn recolor_executable(input: &Path, output: &Path, rgb: &[u8]) -> io::Result<()> {
    let mut original = File::open(input)?;
    let mut palette = read_palette(&original)?;
    recolor_palette(&mut palette, rgb, false)?;

    let mode = original.metadata()?.permissions().mode() & 0o777;
    let mut themed = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)?;
    let result = (|| {
        io::copy(&mut (&mut original).take(PALETTE_OFFSET), &mut themed)?;
        themed.write_all(&palette)?;
        original.seek(SeekFrom::Start(PALETTE_OFFSET + PALETTE_SIZE as u64))?;
        io::copy(&mut original, &mut themed)?;
        themed.set_permissions(fs::Permissions::from_mode(mode))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(output);
    }
    result
}

fn parse_color(color: &OsStr) -> io::Result<&str> {
    color
        .to_str()
        .map(|color| color.strip_prefix('#').unwrap_or(color))
        .filter(|color| is_rgb(color.as_bytes()))
        .ok_or_else(|| io::Error::other("expected a six-digit RGB color such as '#28384a'"))
}

fn launch(input: &Path, theme: &str, args: &[std::ffi::OsString]) -> io::Result<()> {
    let input = input.canonicalize()?;
    let mut palette = read_palette(&File::open(&input)?)?;
    if theme != "--saved-theme" {
        recolor_palette(&mut palette, theme.as_bytes(), true)?;
    }

    let loader = env::current_exe()?.with_file_name("libflarecord.so");
    let loader = loader.canonicalize().map_err(|error| {
        io::Error::other(format!("could not find {}: {error}", loader.display()))
    })?;
    if loader
        .as_os_str()
        .as_bytes()
        .iter()
        .any(|byte| byte.is_ascii_whitespace() || *byte == b':')
    {
        return Err(io::Error::other(
            "the loader path contains whitespace or a colon",
        ));
    }
    let mut preload = loader.into_os_string();
    if let Some(existing) = env::var_os("LD_PRELOAD").filter(|value| !value.is_empty()) {
        preload.push(":");
        preload.push(existing);
    }
    let mut command = Command::new(input);
    command
        .args(args)
        .env("LD_PRELOAD", preload)
        .env("FLARECORD_LAUNCH_PID", process::id().to_string())
        .env("FLARECORD_BACKGROUND", theme)
        .env_remove(BLOCK_TELEMETRY_ENV);
    if Preferences::load().is_ok_and(|prefs| {
        prefs
            .plugins
            .get(BLOCK_TELEMETRY_ID)
            .is_some_and(|plugin| plugin.enabled)
    }) {
        command
            .env(BLOCK_TELEMETRY_ENV, "1")
            .env("DISCORD_DESKTOP_CRASH_REPORTS", "0");
    }
    Err(command.exec())
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let result = match args.as_slice() {
        [command, input, color, phoenix_args @ ..] if command == "launch" => {
            let theme = if color == "--saved-theme" {
                Ok("--saved-theme")
            } else {
                parse_color(color)
            };
            theme.and_then(|theme| launch(Path::new(input), theme, phoenix_args))
        }
        [input, output, color] if input != "launch" => parse_color(color).and_then(|rgb| {
            let output = Path::new(output);
            recolor_executable(Path::new(input), output, rgb.as_bytes())?;
            println!("Created {}", output.display());
            Ok(())
        }),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::FAILURE;
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("Flarecord: {error}");
            ExitCode::FAILURE
        }
    }
}
