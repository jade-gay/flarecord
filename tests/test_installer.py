"""Exercise the curl installer without downloading or changing Discord."""

import errno
import fcntl
import hashlib
import os
from pathlib import Path
import pty
import select
import shutil
import subprocess
import tarfile
import tempfile
import termios
import time
import unittest


INSTALLER = Path(__file__).resolve().parents[1] / "install.sh"


class InstallerTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory(prefix="flarecord-installer-test-")
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.home = self.root / "home"
        self.home.mkdir()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.release = self.root / "release"
        self.release.mkdir()
        self.log = self.root / "calls"
        self.env = dict(os.environ, HOME=str(self.home),
                        XDG_CONFIG_HOME=str(self.home / "config with spaces"),
                        PATH=f"{self.bin}:{os.environ['PATH']}",
                        TEST_RELEASE=str(self.release), TEST_LOG=str(self.log))
        self.stub("id", "printf '1000\\n'\n")
        self.stub("uname", 'case "$1" in -s) echo Linux;; -m) echo x86_64;; esac\n')
        self.stub("curl", '''
[[ ${TEST_DOWNLOAD_FAIL:-} != 1 ]] || exit 22
while [[ $# -gt 0 ]]; do
    case "$1" in
        https:*) url=$1; shift ;;
        --output) output=$2; shift 2 ;;
        *) shift ;;
    esac
done
cp "$TEST_RELEASE/${url##*/}" "$output"
''')
        payload = self.root / "payload"
        payload.mkdir()
        binary = payload / "flarecord"
        binary.write_text('#!/bin/bash\nprintf "%s\\n" "$@" > "$TEST_LOG"\nexit "${TEST_NATIVE_EXIT:-0}"\n')
        binary.chmod(0o700)
        (payload / "libflarecord.so").write_text("fixture library")
        archive = self.release / "flarecord-linux-x86_64.tar.gz"
        with tarfile.open(archive, "w:gz") as package:
            for name in ("flarecord", "libflarecord.so"):
                package.add(payload / name, arcname=name)
        self.checksum = self.release / f"{archive.name}.sha256"
        self.checksum.write_text(f"{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}\n")

    def stub(self, name, source):
        path = self.bin / name
        path.write_text("#!/bin/bash\nset -eu\n" + source)
        path.chmod(0o700)

    def phoenix(self, version="2.0.101652", installed=False):
        path = Path(self.env["XDG_CONFIG_HOME"]) / "discord" / f"phoenix-{version}" / "bin/discord-phoenix"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("fixture Phoenix")
        path.chmod(0o700)
        if installed:
            backup = path.parent / ".flarecord/original"
            backup.parent.mkdir()
            backup.write_text("original Phoenix")
        return path

    def run_installer(self, *args, answers=()):
        master, slave = pty.openpty()

        def terminal():
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)

        # Pipe the script on stdin, exactly as the documented curl command does.
        with INSTALLER.open("rb") as script:
            process = subprocess.Popen(["bash", "-s", "--", *args], stdin=script,
                                       stdout=slave, stderr=slave, env=self.env,
                                       preexec_fn=terminal)
        os.close(slave)
        output = b""
        try:
            deadline = time.monotonic() + 10
            pending = iter(answers)
            prompt = next(pending, None)
            while time.monotonic() < deadline:
                if select.select([master], [], [], 0.1)[0]:
                    try:
                        chunk = os.read(master, 65536)
                    except OSError as error:
                        if error.errno == errno.EIO:
                            break
                        raise
                    if not chunk:
                        break
                    output += chunk
                    if prompt and prompt[0].encode() in output:
                        os.write(master, (prompt[1] + "\n").encode())
                        prompt = next(pending, None)
            else:
                self.fail(f"Installer timed out: {output.decode()}")
            code = process.wait(timeout=2)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
            os.close(master)
        self.assertFalse(list(self.home.glob(".flarecord-installer.*")))
        return code, output.decode()

    def test_menu_install(self):
        target = self.phoenix()
        code, output = self.run_installer(answers=(("Choose [1-3]:", "1"), ("Continue?", "y")))
        self.assertEqual(code, 0, output)
        self.assertEqual(self.log.read_text().splitlines(), ["install", str(target)])

    def test_uninstall_finds_backup_in_older_copy(self):
        target = self.phoenix("2.0.101321", installed=True)
        self.phoenix()
        code, output = self.run_installer("uninstall", answers=(("Continue?", "yes"),))
        self.assertEqual(code, 0, output)
        self.assertEqual(self.log.read_text().splitlines(), ["uninstall", str(target)])

    def test_multiple_copies(self):
        older = self.phoenix("2.0.101321")
        self.phoenix()
        code, output = self.run_installer("install", answers=(("Choose a number:", "2"), ("Continue?", "y")))
        self.assertEqual(code, 0, output)
        self.assertEqual(self.log.read_text().splitlines(), ["install", str(older)])

    def test_explicit_path(self):
        target = self.phoenix()
        code, output = self.run_installer("install", str(target), answers=(("Continue?", "y"),))
        self.assertEqual(code, 0, output)
        self.assertEqual(self.log.read_text().splitlines(), ["install", str(target)])

    def start_phoenix(self):
        target = self.phoenix()
        shutil.copyfile(shutil.which("sleep"), target)
        target.chmod(0o700)
        process = subprocess.Popen([str(target), "60"])

        def cleanup():
            if process.poll() is None:
                process.kill()
            process.wait(timeout=2)
        self.addCleanup(cleanup)
        return target, process

    def test_restarts_running_phoenix_with_its_arguments(self):
        target, process = self.start_phoenix()
        restart_log = self.root / "restart"
        self.env["TEST_RESTART_LOG"] = str(restart_log)
        # Record the detached relaunch without leaving a background client.
        self.stub("setsid", 'printf "%s\\n" "$@" > "$TEST_RESTART_LOG"\n')
        code, output = self.run_installer("install", str(target), answers=(("Continue?", "y"),))
        self.assertEqual(code, 0, output)
        self.assertEqual(process.wait(timeout=2), -15)
        deadline = time.monotonic() + 2
        while not restart_log.exists() and time.monotonic() < deadline:
            time.sleep(0.01)
        self.assertEqual(restart_log.read_text().splitlines(), ["--fork", str(target), "60"])
        self.assertIn("Restarting discord-phoenix", output)

    def test_failed_install_leaves_running_phoenix_alone(self):
        target, process = self.start_phoenix()
        self.env["TEST_NATIVE_EXIT"] = "17"
        code, output = self.run_installer("install", str(target), answers=(("Continue?", "y"),))
        self.assertEqual(code, 17, output)
        self.assertIsNone(process.poll())
        self.assertNotIn("Restarting discord-phoenix", output)

    def test_cancellation(self):
        self.phoenix()
        code, output = self.run_installer("install", answers=(("Continue?", "n"),))
        self.assertEqual(code, 0, output)
        self.assertFalse(self.log.exists())

    def test_bad_checksum(self):
        self.phoenix()
        self.checksum.write_text("0" * 64 + "  archive\n")
        code, output = self.run_installer("install", answers=(("Continue?", "y"),))
        self.assertNotEqual(code, 0, output)
        self.assertIn("checksum check", output)
        self.assertFalse(self.log.exists())

    def test_download_failure(self):
        self.phoenix()
        self.env["TEST_DOWNLOAD_FAIL"] = "1"
        code, output = self.run_installer("install", answers=(("Continue?", "y"),))
        self.assertNotEqual(code, 0, output)
        self.assertIn("Could not download", output)
        self.assertFalse(self.log.exists())

    def test_native_error_is_preserved(self):
        self.phoenix()
        self.env["TEST_NATIVE_EXIT"] = "17"
        code, output = self.run_installer("install", answers=(("Continue?", "y"),))
        self.assertEqual(code, 17, output)
        self.assertNotIn("Done.", output)

    def test_no_installation(self):
        code, output = self.run_installer("install")
        self.assertNotEqual(code, 0, output)
        self.assertIn("No matching Phoenix", output)
        self.assertFalse(self.log.exists())

    def test_help_and_invalid_action(self):
        self.assertEqual(self.run_installer("--help")[0], 0)
        self.assertNotEqual(self.run_installer("invalid")[0], 0)

    def test_unsupported_architecture(self):
        self.stub("uname", 'case "$1" in -s) echo Linux;; -m) echo aarch64;; esac\n')
        code, output = self.run_installer("install")
        self.assertNotEqual(code, 0, output)
        self.assertIn("Linux x86-64", output)

    def test_root(self):
        self.stub("id", "echo 0\n")
        code, output = self.run_installer("install")
        self.assertNotEqual(code, 0, output)
        self.assertIn("without sudo", output)


if __name__ == "__main__":
    unittest.main()
