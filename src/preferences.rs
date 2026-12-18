use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub(crate) const BLOCK_TELEMETRY_ID: &str = "builtin/block-telemetry";
pub(crate) const BLOCK_TELEMETRY_ENV: &str = "FLARECORD_BLOCK_TELEMETRY";

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct Preferences {
    pub theme: Option<String>,
    pub macchiato_accent: MacchiatoAccent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_version: Option<String>,
    pub muted_themes: BTreeMap<String, bool>,
    pub plugins: BTreeMap<String, PluginPreferences>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
pub(crate) struct PluginPreferences {
    pub enabled: bool,
    pub options: BTreeMap<String, bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_volume: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume_multiplier: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement_site: Option<String>,
}

pub(crate) fn directory() -> io::Result<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
        .map(|root| root.join("flarecord"))
        .ok_or_else(|| io::Error::other("could not locate the Flarecord settings directory"))
}

impl Preferences {
    pub fn load() -> io::Result<Self> {
        Self::read(&directory()?)
    }

    pub fn update(edit: impl FnOnce(&mut Self)) -> io::Result<()> {
        Self::try_update(|settings| {
            edit(settings);
            Ok(())
        })
    }

    pub fn try_update<T>(edit: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        let directory = directory()?;
        fs::create_dir_all(&directory)?;
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(directory.join("settings.lock"))?;
        lock.lock()?;
        let mut settings = Self::read(&directory)?;
        let value = edit(&mut settings)?;
        let path = directory.join("settings.json");
        let temp = directory.join(format!("settings.{}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        let result = (|| {
            serde_json::to_writer_pretty(&mut file, &settings)?;
            file.write_all(b"\n")?;
            file.sync_all()?;
            fs::rename(&temp, &path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(temp);
        }
        result.map(|()| value)
    }

    fn read(directory: &Path) -> io::Result<Self> {
        match File::open(directory.join("settings.json")) {
            Ok(file) => serde_json::from_reader(file).map_err(io::Error::from),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
    }
}

// Official Macchiato accents: https://github.com/catppuccin/palette/blob/main/palette.json
// Palette copyright (c) 2021 Catppuccin, MIT; license in the bundled theme CSS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum MacchiatoAccent {
    Rosewater,
    Flamingo,
    Pink,
    Red,
    Maroon,
    Peach,
    Yellow,
    Green,
    Teal,
    Sky,
    Sapphire,
    Blue,
    Lavender,
    #[default]
    #[serde(other)]
    Mauve,
}

impl MacchiatoAccent {
    pub const ALL: [Self; 14] = [
        Self::Rosewater,
        Self::Flamingo,
        Self::Pink,
        Self::Mauve,
        Self::Red,
        Self::Maroon,
        Self::Peach,
        Self::Yellow,
        Self::Green,
        Self::Teal,
        Self::Sky,
        Self::Sapphire,
        Self::Blue,
        Self::Lavender,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Rosewater => "Rosewater",
            Self::Flamingo => "Flamingo",
            Self::Pink => "Pink",
            Self::Mauve => "Mauve",
            Self::Red => "Red",
            Self::Maroon => "Maroon",
            Self::Peach => "Peach",
            Self::Yellow => "Yellow",
            Self::Green => "Green",
            Self::Teal => "Teal",
            Self::Sky => "Sky",
            Self::Sapphire => "Sapphire",
            Self::Blue => "Blue",
            Self::Lavender => "Lavender",
        }
    }

    pub fn rgb(self) -> [u8; 6] {
        match self {
            Self::Rosewater => *b"f4dbd6",
            Self::Flamingo => *b"f0c6c6",
            Self::Pink => *b"f5bde6",
            Self::Mauve => *b"c6a0f6",
            Self::Red => *b"ed8796",
            Self::Maroon => *b"ee99a0",
            Self::Peach => *b"f5a97f",
            Self::Yellow => *b"eed49f",
            Self::Green => *b"a6da95",
            Self::Teal => *b"8bd5ca",
            Self::Sky => *b"91d7e3",
            Self::Sapphire => *b"7dc4e4",
            Self::Blue => *b"8aadf4",
            Self::Lavender => *b"b7bdf8",
        }
    }
}
