use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::Duration;

use serde::Deserialize;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const RELEASES: &str = "https://github.com/jade-gay/flarecord/releases/download";
const ARCHIVE: &str = "flarecord-linux-x86_64.tar.gz";
const INTERVAL: Duration = Duration::from_secs(30 * 60);
static STATE: Mutex<State> = Mutex::new(State {
    message: String::new(),
    release: None,
    busy: false,
    refresh: false,
});
static WAKE: Condvar = Condvar::new();
static STARTED: OnceLock<()> = OnceLock::new();

struct State {
    message: String,
    release: Option<String>,
    busy: bool,
    refresh: bool,
}

pub(crate) struct View {
    pub message: String,
    pub can_update: bool,
    pub busy: bool,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
}

fn version(text: &str) -> io::Result<[u64; 3]> {
    let parts = text.strip_prefix('v').unwrap_or(text).split('.');
    let parts = parts.collect::<Vec<_>>();
    if parts.len() != 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(io::Error::other("Invalid release version"));
    }
    let mut result = [0; 3];
    for (slot, part) in result.iter_mut().zip(parts) {
        *slot = part.parse().map_err(io::Error::other)?;
    }
    Ok(result)
}

fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut command = Command::new(program);
    command
        .env_remove("LD_PRELOAD")
        .env_remove("FLARECORD_LAUNCH_PID")
        .env_remove("FLARECORD_BACKGROUND")
        .stdin(Stdio::null());
    command
}

fn checked(command: &mut Command) -> io::Result<Vec<u8>> {
    let output = command.output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

fn curl(url: &str) -> Command {
    let mut curl = command("curl");
    curl.args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--connect-timeout",
        "15",
        "--max-time",
        "180",
        "--user-agent",
        concat!("Flarecord/", env!("CARGO_PKG_VERSION")),
    ]);
    curl.arg(url);
    curl
}

fn check() -> io::Result<Option<String>> {
    let data = checked(
        curl("https://api.github.com/repos/jade-gay/flarecord/releases/latest").args([
            "--max-filesize",
            "1048576",
            "--header",
            "Accept: application/vnd.github+json",
        ]),
    )?;
    available_release(&data)
}

fn available_release(data: &[u8]) -> io::Result<Option<String>> {
    let release: Release = serde_json::from_slice(data)?;
    if release.draft || release.prerelease {
        return Err(io::Error::other(
            "GitHub returned an unpublished or prerelease build",
        ));
    }
    let newer = version(&release.tag_name)? > version(VERSION)?;
    for name in [ARCHIVE.to_owned(), format!("{ARCHIVE}.sha256")] {
        if !release.assets.iter().any(|asset| asset.name == name) {
            return Err(io::Error::other(format!("Release is missing {name}")));
        }
    }
    Ok(newer.then_some(release.tag_name))
}

pub(crate) fn start() {
    STARTED.get_or_init(|| {
        if let Err(error) = std::thread::Builder::new()
            .name("flarecord-updater".into())
            .spawn(|| {
                loop {
                    {
                        let mut state = STATE.lock().unwrap();
                        if state.busy {
                            let (guard, _) =
                                WAKE.wait_timeout(state, Duration::from_secs(1)).unwrap();
                            drop(guard);
                            continue;
                        }
                        state.busy = true;
                        state.refresh = false;
                        state.message = "Checking GitHub releases…".into();
                    }
                    let result = check();
                    let mut state = STATE.lock().unwrap();
                    match result {
                        Ok(tag) => {
                            state.message = tag.as_ref().map_or_else(
                                || format!("Flarecord {VERSION} is up to date."),
                                |tag| format!("Update available: {tag} (installed: {VERSION})."),
                            );
                            state.release = tag;
                        }
                        Err(error) => {
                            state.message = format!("Could not check for updates: {error}");
                            state.release = None;
                        }
                    }
                    state.busy = false;
                    let (guard, _) = WAKE
                        .wait_timeout_while(state, INTERVAL, |s| !s.refresh)
                        .unwrap();
                    drop(guard);
                }
            })
        {
            STATE.lock().unwrap().message = format!("Could not start update checker: {error}");
        }
    });
}

pub(crate) fn view() -> View {
    let state = STATE.lock().unwrap();
    View {
        message: state.message.clone(),
        can_update: state.release.is_some() && !state.busy,
        busy: state.busy,
    }
}

pub(crate) fn refresh() {
    let mut state = STATE.lock().unwrap();
    if !state.busy {
        state.refresh = true;
        WAKE.notify_one();
    }
}

pub(crate) fn download() -> io::Result<()> {
    let mut state = STATE.lock().unwrap();
    if state.busy {
        return Ok(());
    }
    let Some(tag) = state.release.clone() else {
        return Ok(());
    };
    let target = fs::read_link("/proc/self/exe")?;
    if !target
        .parent()
        .unwrap()
        .join(".flarecord/original")
        .is_file()
    {
        return Err(io::Error::other(
            "Install Flarecord with install.sh to use in-app updates.",
        ));
    }
    state.busy = true;
    state.message = "Downloading and installing update. Discord will restart when ready…".into();
    if let Err(error) = std::thread::Builder::new()
        .name("flarecord-install-update".into())
        .spawn(move || {
            let result = install(&tag, &target);
            let mut state = STATE.lock().unwrap();
            state.busy = false;
            state.message = match result {
                Ok(()) => "Update installed. Restarting Discord…".into(),
                Err(error) => format!("Update failed: {error}"),
            };
        })
    {
        state.busy = false;
        return Err(error);
    }
    Ok(())
}

struct Work(PathBuf);
impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn install(tag: &str, target: &Path) -> io::Result<()> {
    version(tag)?;
    let home = env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is unset"))?;
    let directory = checked(
        command("mktemp")
            .arg("-d")
            .arg(PathBuf::from(home).join(".flarecord-updater.XXXXXXXX")),
    )?;
    let work = Work(PathBuf::from(OsString::from_vec(
        directory.strip_suffix(b"\n").unwrap_or(&directory).to_vec(),
    )));
    let archive = work.0.join(ARCHIVE);
    let digest = checked(
        curl(&format!("{RELEASES}/{tag}/{ARCHIVE}.sha256")).args(["--max-filesize", "4096"]),
    )?;
    let checksum = String::from_utf8(digest).map_err(io::Error::other)?;
    let checksum = checksum.split_whitespace().next().unwrap_or("");
    if checksum.len() != 64 || !checksum.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::other("Invalid release checksum"));
    }
    checked(
        curl(&format!("{RELEASES}/{tag}/{ARCHIVE}"))
            .arg("--output")
            .arg(&archive)
            .args(["--max-filesize", "268435456"]),
    )?;
    let actual = checked(command("sha256sum").arg(&archive))?;
    if !String::from_utf8_lossy(&actual).starts_with(&checksum.to_ascii_lowercase()) {
        return Err(io::Error::other(
            "Download failed its SHA-256 checksum check",
        ));
    }
    checked(
        command("tar")
            .arg("-xzf")
            .arg(&archive)
            .arg("-C")
            .arg(&work.0)
            .args([
                "--no-same-owner",
                "--no-same-permissions",
                "flarecord",
                "libflarecord.so",
            ]),
    )?;
    for name in ["flarecord", "libflarecord.so"] {
        if !fs::symlink_metadata(work.0.join(name))?
            .file_type()
            .is_file()
        {
            return Err(io::Error::other("Release is missing its regular binaries"));
        }
    }
    let binary = work.0.join("flarecord");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    checked(command(&binary).arg("install").arg(target))?;
    drop(work);
    restart(target)
}

fn restart(target: &Path) -> io::Result<()> {
    let cmdline = fs::read("/proc/self/cmdline")?;
    let arguments = cmdline
        .strip_suffix(&[0])
        .unwrap_or(&cmdline)
        .split(|&b| b == 0)
        .skip(1)
        .map(|arg| OsString::from_vec(arg.to_vec()))
        .collect::<Vec<_>>();
    // A separate session survives Discord's shutdown. Wait for this exact process
    // before starting the same executable with its profile and launch arguments.
    let mut child = command("setsid");
    child.arg("bash");
    child
        .args([
            "-c",
            r#"
kill -TERM "$1" || exit 1
for ((n=0; n<300; n++)); do
    [[ -e /proc/$1/exe ]] || { shift; exec "$@"; }
    sleep 0.1
done
printf 'Flarecord: Discord did not exit; reopen it to finish the update.\n' >&2
"#,
            "flarecord-restart",
        ])
        .arg(process::id().to_string())
        .arg(target)
        .args(arguments)
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = child.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compares_numeric_release_versions_and_rejects_paths() {
        assert!(version("v0.1.10").unwrap() > version("0.1.2").unwrap());
        assert!(version("v1.0.0").unwrap() > version("0.99.99").unwrap());
        assert_eq!(version("v0.1.2").unwrap(), [0, 1, 2]);
        for invalid in [
            "../main",
            "v0.1.3/asset",
            "v0.1.3-beta",
            "0.1",
            "0.1.2.3",
            "0..2",
        ] {
            assert!(version(invalid).is_err());
        }
    }

    #[test]
    fn checks_published_versions_and_required_release_assets() {
        let mut release = serde_json::json!({
            "tag_name": "v999.0.0", "draft": false, "prerelease": false,
            "assets": [{"name": ARCHIVE}, {"name": format!("{ARCHIVE}.sha256")}]
        });
        let parse = |value: &serde_json::Value| available_release(value.to_string().as_bytes());
        assert_eq!(parse(&release).unwrap().as_deref(), Some("v999.0.0"));
        release["tag_name"] = VERSION.into();
        assert_eq!(parse(&release).unwrap(), None);
        release["tag_name"] = "v0.0.0".into();
        assert_eq!(parse(&release).unwrap(), None);
        release["prerelease"] = true.into();
        assert!(parse(&release).is_err());
        release["prerelease"] = false.into();
        release["draft"] = true.into();
        assert!(parse(&release).is_err());
        release["draft"] = false.into();
        release["assets"] = serde_json::json!([{"name": ARCHIVE}]);
        assert!(parse(&release).is_err());
        assert!(available_release(b"not JSON").is_err());
    }

    // Run command fixtures in a child harness so PATH and HOME stay local to
    // this test process and cannot affect other tests running concurrently.
    #[test]
    fn install_fixture_child() {
        let Some(root) = env::var_os("FLARECORD_UPDATE_FIXTURE") else {
            return;
        };
        let root = PathBuf::from(root);
        let result = install("v999.0.0", &root.join("discord-phoenix"));
        if env::var_os("FIXTURE_FAILURE").is_some() {
            assert!(result.is_err());
        } else {
            result.unwrap();
        }
    }

    #[test]
    fn verifies_download_before_install_and_restarts_only_after_success() {
        let directory =
            checked(command("mktemp").args(["-d", "/tmp/flarecord-update-test.XXXXXXXX"])).unwrap();
        let work = Work(PathBuf::from(String::from_utf8(directory).unwrap().trim()));
        let root = &work.0;
        let bin = root.join("bin");
        let payload = root.join("payload");
        fs::create_dir(&bin).unwrap();
        fs::create_dir(&payload).unwrap();
        let script = |path: PathBuf, source: &str| {
            fs::write(&path, format!("#!/bin/bash\nset -eu\n{source}\n")).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        };
        script(
            payload.join("flarecord"),
            r#"
[[ $1 == install && $2 == "$FLARECORD_UPDATE_FIXTURE/discord-phoenix" ]]
printf installed > "$FLARECORD_UPDATE_FIXTURE/installed"
[[ ${FIXTURE_FAILURE:-} != native ]]
"#,
        );
        fs::write(payload.join("libflarecord.so"), "fixture").unwrap();
        let archive = root.join(ARCHIVE);
        checked(
            command("tar")
                .arg("-czf")
                .arg(&archive)
                .arg("-C")
                .arg(&payload)
                .args(["flarecord", "libflarecord.so"]),
        )
        .unwrap();
        let digest = checked(command("sha256sum").arg(&archive)).unwrap();
        let checksum = root.join(format!("{ARCHIVE}.sha256"));
        script(
            bin.join("curl"),
            r#"
url= output=
while (( $# )); do
    case "$1" in
        https:*) url=$1; shift ;;
        --output) output=$2; shift 2 ;;
        *) shift ;;
    esac
done
source="$FLARECORD_UPDATE_FIXTURE/${url##*/}"
if [[ -n $output ]]; then cp "$source" "$output"; else cat "$source"; fi
"#,
        );
        script(
            bin.join("setsid"),
            r#"printf restart > "$FLARECORD_UPDATE_FIXTURE/restarted""#,
        );
        for failure in [None, Some("checksum"), Some("native")] {
            let _ = fs::remove_file(root.join("installed"));
            let _ = fs::remove_file(root.join("restarted"));
            fs::write(
                &checksum,
                if failure == Some("checksum") {
                    vec![b'0'; 64]
                } else {
                    digest.clone()
                },
            )
            .unwrap();
            let mut child = Command::new(env::current_exe().unwrap());
            child
                .args(["--exact", "updater::tests::install_fixture_child"])
                .env("FLARECORD_UPDATE_FIXTURE", root)
                .env("HOME", root)
                .env(
                    "PATH",
                    format!("{}:{}", bin.display(), env::var("PATH").unwrap()),
                );
            if let Some(failure) = failure {
                child.env("FIXTURE_FAILURE", failure);
            }
            checked(&mut child).unwrap();
            assert_eq!(root.join("installed").exists(), failure != Some("checksum"));
            // Reap the mocked restart command before inspecting its result.
            for _ in 0..100 {
                if root.join("restarted").exists() {
                    break;
                }
                if failure.is_some() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(root.join("restarted").exists(), failure.is_none());
            assert!(!fs::read_dir(root).unwrap().any(|entry| {
                entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".flarecord-updater.")
            }));
        }
    }
}
