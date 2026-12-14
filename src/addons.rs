pub(crate) mod plugins;
pub(crate) mod themes;

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;

const MAX_ADDON_BYTES: u64 = 128 * 1024;

pub(crate) struct Source {
    pub id: String,
    pub name: String,
    pub text: io::Result<String>,
}

pub(crate) fn local_sources(kind: &str, suffix: &str) -> io::Result<Vec<Source>> {
    let directory = crate::preferences::directory()?.join(kind);
    let files = match fs::read_dir(directory) {
        Ok(files) => files,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut sources = Vec::new();
    for file in files {
        let file = file?;
        if !file.file_type()?.is_file() {
            continue;
        }
        let name = file.file_name();
        let Some(stem) = name.to_str().and_then(|name| name.strip_suffix(suffix)) else {
            continue;
        };
        if stem.is_empty() || stem.len() > 100 {
            continue;
        }
        sources.push(Source {
            id: format!("local/{stem}"),
            name: stem.replace(['-', '_'], " "),
            text: read_source(&file.path()),
        });
    }
    sources.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(sources)
}

fn read_source(path: &Path) -> io::Result<String> {
    let mut contents = String::new();
    File::open(path)?
        .take(MAX_ADDON_BYTES + 1)
        .read_to_string(&mut contents)?;
    if contents.len() as u64 > MAX_ADDON_BYTES {
        return Err(io::Error::other("add-on file exceeds 128 KiB"));
    }
    Ok(contents)
}
