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
