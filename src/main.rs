use std::env;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, ExitCode};

mod client;
mod install;
mod palette;
#[allow(
    dead_code,
    reason = "preference writes are used by the preload library"
)]
mod preferences;

use client::{Client, NativeBuild, Palette};
use palette::{is_rgb, recolor_palette};
use preferences::{BLOCK_TELEMETRY_ENV, BLOCK_TELEMETRY_ID, Preferences};

const USAGE: &str = "Usage:
  flarecord install [phoenix-executable|--installed]
  flarecord uninstall [phoenix-executable|--installed]
  flarecord launch <phoenix-executable|--installed> <RRGGBB|--saved-theme> [phoenix-arguments...]
  flarecord <phoenix-executable> <new-executable> <RRGGBB>

Install patches Phoenix for regular Discord launches.
Uninstall restores the original executable.
Launch applies the color at startup using libflarecord.so beside the CLI.
The last form creates a themed copy. Put the copy beside the original.
Requires Discord Phoenix on Linux x86-64.";

fn recolor_executable(input: &Path, output: &Path, rgb: &[u8]) -> io::Result<()> {
    let mut original = File::open(input)?;
    let Palette {
        offset,
        bytes: mut palette,
        ..
    } = Client::read(&original)?.palette?;
    recolor_palette(&mut palette, rgb, false)?;
    // ELF inspection seeks through the input. Copy the prefix from byte zero.
    original.rewind()?;

    let mode = original.metadata()?.permissions().mode() & 0o777;
    let mut themed = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(output)?;
    let result = (|| {
        io::copy(&mut (&mut original).take(offset), &mut themed)?;
        themed.write_all(&palette)?;
        original.seek(SeekFrom::Start(offset + palette.len() as u64))?;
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

fn installed_phoenix() -> io::Result<PathBuf> {
    let config = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .ok_or_else(|| io::Error::other("could not locate the user configuration directory"))?;
    let directory = config.join("discord");
    let entries = fs::read_dir(&directory).map_err(|error| {
        io::Error::new(error.kind(), format!("{}: {error}", directory.display()))
    })?;
    entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let numbers = name.to_str()?.strip_prefix("phoenix-")?.split('.');
            let mut numbers = numbers.map(str::parse::<u32>);
            let version = [
                numbers.next()?.ok()?,
                numbers.next()?.ok()?,
                numbers.next()?.ok()?,
            ];
            if numbers.next().is_some() {
                return None;
            }
            let executable = entry.path().join("bin/discord-phoenix");
            executable.is_file().then_some((version, executable))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, executable)| executable)
        .ok_or_else(|| {
            io::Error::other(format!(
                "no Discord Phoenix installation in {}",
                directory.display()
            ))
        })
}

fn resolve_phoenix(input: &Path) -> io::Result<PathBuf> {
    if input == Path::new("--installed") {
        installed_phoenix()
    } else {
        Ok(input.to_owned())
    }
}

fn launch(input: &Path, theme: &str, args: &[std::ffi::OsString]) -> io::Result<()> {
    let input = resolve_phoenix(input)?
        .canonicalize()
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", input.display())))?;
    let client = Client::read(&File::open(&input)?)?;
    let mut command = Command::new(input);
    if !client.installed {
        command.env("LD_PRELOAD", preload_library()?);
    }
    command
        .args(args)
        .env("FLARECORD_LAUNCH_PID", process::id().to_string())
        .env("FLARECORD_BACKGROUND", theme)
        .env_remove(BLOCK_TELEMETRY_ENV);
    if Preferences::load().is_ok_and(|prefs| {
        prefs
            .plugins
            .get(BLOCK_TELEMETRY_ID)
            .is_some_and(|plugin| plugin.enabled)
    }) {
        if client.build == NativeBuild::Unknown {
            return Err(io::Error::other(
                "Block Telemetry is enabled and its transport hook has not been verified for this Phoenix build",
            ));
        }
        command
            .env(BLOCK_TELEMETRY_ENV, "1")
            .env("DISCORD_DESKTOP_CRASH_REPORTS", "0");
    }
    Err(command.exec())
}

fn preload_library() -> io::Result<std::ffi::OsString> {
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
    Ok(preload)
}

fn change_installation(input: &Path, install: bool) -> io::Result<()> {
    let input = resolve_phoenix(input)?;
    if install {
        let library = env::current_exe()?.with_file_name("libflarecord.so");
        install::change(&input, Some(&library))?;
        println!("Installed Flarecord in {}", input.display());
    } else {
        install::change(&input, None)?;
        println!("Restored {}", input.display());
    }
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if matches!(args.as_slice(), [flag] if flag == "--help" || flag == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let result = match args.as_slice() {
        [command] | [command, _] if command == "install" || command == "uninstall" => {
            let input = args
                .get(1)
                .map_or_else(|| Path::new("--installed"), Path::new);
            change_installation(input, command == "install")
        }
        [command, input, color, phoenix_args @ ..] if command == "launch" => {
            let theme = if color == "--saved-theme" {
                Ok("--saved-theme")
            } else {
                parse_color(color)
            };
            theme.and_then(|theme| launch(Path::new(input), theme, phoenix_args))
        }
        [input, output, color] if input != "install" && input != "uninstall" => parse_color(color)
            .and_then(|rgb| {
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
