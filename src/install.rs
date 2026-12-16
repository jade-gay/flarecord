use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::Path;
use std::process;

use crate::client::{Client, NativeBuild};

mod elf;

pub(crate) fn change(target: &Path, library: Option<&Path>) -> io::Result<()> {
    let target = target.canonicalize()?;
    let parent = target.parent().unwrap();
    let directory = File::open(parent)?;
    directory.lock()?;
    let original = File::open(&target)?;
    let metadata = original.metadata()?;
    if !metadata.is_file() || metadata.mode() & 0o111 == 0 || metadata.mode() & 0o6000 != 0 {
        return Err(io::Error::other(
            "expected an ordinary executable Phoenix file",
        ));
    }
    let client = Client::read(&original)?;
    let support = parent.join(".flarecord");
    let backup = support.join("original");
    let loader = support.join("libflarecord.so");

    let support_exists = match fs::symlink_metadata(&support) {
        Ok(info) if info.is_dir() => true,
        Ok(_) => return Err(io::Error::other("expected a .flarecord directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    let has_backup = match fs::symlink_metadata(&backup) {
        Ok(info) if info.is_file() => {
            let saved = Client::read(&File::open(&backup)?)?;
            if saved.installed
                || saved.build != client.build
                || (!client.installed && !same_file(&metadata, &info))
            {
                return Err(io::Error::other(
                    "the Flarecord backup does not match this Phoenix executable",
                ));
            }
            true
        }
        Ok(_) => return Err(io::Error::other("expected a regular Flarecord backup")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    if client.installed && !has_backup {
        return Err(io::Error::other("the original Phoenix backup is missing"));
    }

    let Some(library) = library else {
        if has_backup {
            ensure_same_file(&target, &metadata)?;
            if client.installed {
                fs::rename(&backup, &target)?;
            } else {
                fs::remove_file(&backup)?;
            }
            directory.sync_all()?;
            match fs::remove_file(loader) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::NotFound => (),
                Err(error) => return Err(error),
            }
            fs::remove_dir(support)?;
            return directory.sync_all();
        }
        return Err(io::Error::other(
            "Flarecord is not installed in this executable",
        ));
    };

    if client.build == NativeBuild::Unknown {
        return Err(io::Error::other(
            "installation requires a supported Phoenix build",
        ));
    }
    let palette = client.palette?;
    let stage = parent.join(format!(".flarecord-stage-{}", process::id()));
    DirBuilder::new().mode(0o700).create(&stage)?;
    let result = (|| {
        let staged_loader = stage.join("libflarecord.so");
        fs::copy(library, &staged_loader).map_err(|error| {
            io::Error::new(error.kind(), format!("{}: {error}", library.display()))
        })?;
        File::open(&staged_loader)?.sync_all()?;
        let staged_target = stage.join("discord-phoenix");
        if !client.installed {
            fs::copy(&target, &staged_target)?;
            fs::set_permissions(&staged_target, fs::Permissions::from_mode(0o700))?;
            let patched = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&staged_target)?;
            elf::add_dependency(&patched)?;
            let verified = Client::read(&patched)?;
            let patched_palette = verified.palette?;
            if !verified.installed
                || verified.build != client.build
                || patched_palette.address != palette.address
                || patched_palette.bytes != palette.bytes
            {
                return Err(io::Error::other("patched Phoenix failed validation"));
            }
            patched.set_permissions(metadata.permissions())?;
            patched.sync_all()?;
        }
        ensure_same_file(&target, &metadata)?;
        if !support_exists {
            fs::create_dir(&support)?;
        }
        if !has_backup {
            // The backup and executable live on the same filesystem. Replacing
            // the entry point leaves the original file available for restoration.
            fs::hard_link(&target, &backup)?;
        }
        if !client.installed {
            ensure_same_file(&backup, &metadata)?;
        }
        fs::rename(&staged_loader, &loader)?;
        File::open(&support)?.sync_all()?;
        directory.sync_all()?;
        if !client.installed {
            ensure_same_file(&target, &metadata)?;
            fs::rename(&staged_target, &target)?;
            directory.sync_all()?;
        }
        Ok(())
    })();
    let cleanup = fs::remove_dir_all(stage);
    result.and(cleanup)
}

fn same_file(first: &Metadata, second: &Metadata) -> bool {
    first.dev() == second.dev() && first.ino() == second.ino()
}

fn ensure_same_file(path: &Path, original: &Metadata) -> io::Result<()> {
    if !same_file(original, &fs::symlink_metadata(path)?) {
        return Err(io::Error::other(
            "the Phoenix executable changed during installation",
        ));
    }
    Ok(())
}
