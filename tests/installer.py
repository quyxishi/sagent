#!/usr/bin/env python3
"""Exercise the piped installer in disposable Linux chroots.

Run as root with Python 3, glibc's ldd, and the installer utilities on PATH.
The release, apt, sudo, editor, and service managers are local fixtures.
"""

import errno
import fcntl
import hashlib
import os
from pathlib import Path
import pty
import re
import select
import shutil
import stat
import subprocess
import tempfile
import termios
import time
import unittest


REPO = Path(__file__).resolve().parents[1]
BINARY = "usr/local/bin/sagent"
CONFIG = "etc/sagent/sagent.toml"
ENV = "etc/sagent/sagent.env"
STATE = "var/lib/sagent"
RELEASE = r"""#!/bin/sh
set -eu
if [ "$*" = --help ]; then exit 0; fi
if [ "$*" = --version ]; then
    printf 'sagent 1.2.3\n'
    exit 0
fi
[ "$PWD" = /etc/sagent ]
[ "$*" = 'check --config /etc/sagent/sagent.toml --env-file /etc/sagent/sagent.env' ]
[ "$(umask)" = 0077 ]
printf '%s\n' check >> /fixture/events
if [ -e /fixture/fail-check ]; then
    rm /fixture/fail-check
    exit 1
fi
"""

CURL = r"""
printf '%s\n' "$*" >> /fixture/downloads
while [ "$#" -gt 0 ]; do
    case "$1" in
        --output) output=$2; shift ;;
        --dump-header) headers=$2; shift ;;
        https://*) url=$1 ;;
    esac
    shift
done
if [ -e "/fixture/timeout-${url##*/}" ]; then exit 28; fi
case "$url" in
    https://github.com/quyxishi/sagent/releases/latest)
        printf '%s' https://github.com/quyxishi/sagent/releases/tag/v1.2.3 ;;
    https://github.com/quyxishi/sagent/releases/download/v1.2.3/SHA256SUMS)
        cat /fixture/SHA256SUMS > "$output" ;;
    https://github.com/quyxishi/sagent/releases/download/v1.2.3/sagent-linux-*)
        [ "${url##*/}" = "sagent-linux-$(cat /fixture/arch)" ]
        if [ -e /fixture/throttle ]; then
            printf 'HTTP/2 302\r\ncontent-length: 10\r\n\r\nHTTP/2 200\r\n' > "$headers"
            if [ ! -e /fixture/unknown ]; then
                printf 'content-length: %s\r\n' "$(stat -c %s /fixture/release)" >> "$headers"
            fi
            printf '\r\n' >> "$headers"
            for part in /fixture/part*; do
                cat "$part" >> "$output"
                sleep 0.15
            done
        else
            cat /fixture/release > "$output"
        fi ;;
    https://raw.githubusercontent.com/quyxishi/sagent/refs/tags/v1.2.3/*)
        cat "/fixture/${url#*/refs/tags/v1.2.3/}" > "$output" ;;
    *) exit 1 ;;
esac
"""

MANAGER = r"""
if [ "${0##*/} $*" = 'systemctl is-active sagent.service' ]; then
    if [ -e /fixture/active ]; then
        printf 'active\n'
        exit 0
    fi
    printf 'inactive\n'
    exit 3
fi
printf '%s %s\n' "${0##*/}" "$*" >> /fixture/events
case "${0##*/} $*" in
    'systemctl show -p FragmentPath --value sagent.service')
        if [ -f /etc/systemd/system/sagent.service ]; then
            printf '%s\n' /etc/systemd/system/sagent.service
        fi ;;
    'rc-service --resolve sagent')
        [ -x /etc/init.d/sagent ] || exit 1
        printf '%s\n' /etc/init.d/sagent ;;
    'systemctl daemon-reload') ;;
    'systemctl start sagent.service'|'rc-service sagent start')
        if [ -e /fixture/restarting ]; then
            rm /fixture/restarting
            [ ! -e /fixture/fail-restart ] || exit 1
            printf '%s\n' restarted >> /fixture/events
        fi
        : > /fixture/active ;;
    'systemctl enable sagent.service'|'rc-update add sagent default')
        : > /fixture/enabled ;;
    'rc-service sagent status')
        [ -e /fixture/active ] || exit 3 ;;
    'systemctl try-restart sagent.service')
        if [ -e /fixture/fail-restart ]; then
            rm -f /fixture/active
            exit 1
        fi
        if [ -e /fixture/active ]; then
            printf '%s\n' restarted >> /fixture/events
        fi ;;
    'systemctl stop sagent.service'|'rc-service --nodeps sagent stop')
        [ ! -e /fixture/fail-stop ] || exit 1
        [ ! -e /fixture/still-active ] || exit 0
        if [ -e /fixture/active ]; then : > /fixture/restarting; fi
        rm -f /fixture/active
        if [ -e /fixture/pending-on-stop ]; then
            printf '%s\n' '{"pending":{}}' > /var/lib/sagent/rotation.json
        fi ;;
    'systemctl --no-reload disable sagent.service')
        rm -f /fixture/enabled ;;
    'systemctl --no-reload --runtime disable sagent.service')
        rm -f /fixture/enabled-runtime ;;
    'rc-update show')
        printf '%s\n' '         nginx | default'
        if [ -e /fixture/enabled ]; then
            printf '%s\n' '        sagent | default custom'
        fi ;;
    'rc-update -- delete sagent default')
        : > /fixture/deleted-default ;;
    'rc-update -- delete sagent custom')
        [ -e /fixture/deleted-default ]
        rm -f /fixture/enabled ;;
    *) exit 1 ;;
esac
"""


class Fixture:
    def __init__(self, base, manager, arch, directory):
        self.root = Path(directory)
        shutil.copytree(base, self.root, dirs_exist_ok=True, symlinks=True)
        os.mknod(self.root / "dev/tty", stat.S_IFCHR | 0o666, os.makedev(5, 0))
        os.mknod(self.root / "dev/null", stat.S_IFCHR | 0o666, os.makedev(1, 3))
        self.manager = manager
        self.arch = arch
        self.service = "etc/systemd/system/sagent.service" if manager == "systemd" else "etc/init.d/sagent"
        self.write("fixture/arch", arch)
        self.write("etc/os-release", 'ID=fixture\nID_LIKE="ubuntu debian"\n')
        if manager == "systemd":
            (self.root / "run/systemd/system").mkdir(parents=True)
        else:
            self.write("run/openrc/softlevel", "default")
        self.set_release(RELEASE)

    def write(self, name, contents, mode=0o644):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(contents, encoding="utf-8")
        path.chmod(mode)

    def read(self, name):
        return (self.root / name).read_text(encoding="utf-8")

    def set_release(self, contents):
        self.write("fixture/release", contents)
        digest = hashlib.sha256(contents.encode()).hexdigest()
        self.write("fixture/SHA256SUMS", f"{digest}  sagent-linux-{self.arch}\n")

    def throttled_release(self, version):
        release = RELEASE.replace("1.2.3", version) + "#" + "x" * 4000000
        self.set_release(release)
        self.write("fixture/throttle", "")
        for i in range(8):
            end = (i + 1) * 500000 if i < 7 else None
            self.write(f"fixture/part{i}", release[i * 500000:end])

    def events(self):
        path = self.root / "fixture/events"
        return path.read_text().splitlines() if path.exists() else []

    def run(self, *answers, uninstall=False, terminal=True, redirect=False, columns=80):
        action = " uninstall" if uninstall else ""
        command = f"cat /fixture/install.sh | /bin/sh -s --{action}"
        if redirect:
            command += " > /fixture/stdout"
        if not terminal:
            result = subprocess.run(
                ["chroot", str(self.root), "/bin/sh", "-c", command],
                stdin=subprocess.DEVNULL, capture_output=True, text=True,
                start_new_session=True, timeout=10,
            )
            return result.returncode, result.stdout + result.stderr

        child, master = pty.fork()
        if child == 0:
            try:
                if hasattr(termios, "tcsetwinsize"):
                    termios.tcsetwinsize(0, (24, columns))
                os.chroot(self.root)
                os.chdir("/")
                os.execve("/bin/sh", ["sh", "-c", command], {"PATH": "/bin", "LC_ALL": "C"})
            finally:
                os._exit(127)
        try:
            end = time.monotonic() + 10
            output = b""
            sent = 0
            while time.monotonic() < end:
                if not select.select([master], [], [], max(0, end - time.monotonic()))[0]:
                    break
                try:
                    chunk = os.read(master, 8192)
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    chunk = b""
                if not chunk:
                    _, status = os.waitpid(child, 0)
                    child = None
                    return os.waitstatus_to_exitcode(status), output.decode()
                output += chunk
                prompts = len(re.findall(rb"\[(?:Y/n|y/N)\] ", output))
                while sent < prompts:
                    if sent >= len(answers):
                        raise AssertionError(f"Unexpected prompt:\n{output.decode()}")
                    os.write(master, (answers[sent] + "\n").encode())
                    sent += 1
            raise AssertionError(f"Installer timed out:\n{output.decode()}")
        finally:
            os.close(master)
            if child is not None:
                os.kill(child, 9)
                os.waitpid(child, 0)


def build_base(root):
    for name in ("bin", "dev", "etc/init.d", "etc/systemd/system", "fixture", "tmp",
                 "usr/local/bin", "var/lib"):
        (root / name).mkdir(parents=True, exist_ok=True)
    for tool in ("sh", "cat", "id", "uname", "awk", "sha256sum", "stat", "mktemp",
                 "install", "mv", "ln", "rm", "rmdir", "flock", "jq", "date", "sleep", "stty", "test"):
        source = shutil.which(tool)
        if source is None:
            raise RuntimeError(f"Missing test dependency {tool}")
        shutil.copy2(source, root / "bin" / tool)
        dependencies = subprocess.check_output(["ldd", source], text=True)
        for dependency in re.findall(r"(?:=> )?(/\S+) \(", dependencies):
            target = root / dependency.lstrip("/")
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(dependency, target)
    for name in ("install.sh", "sagent.toml", "systemd/sagent.service", "openrc/sagent", ".env.example"):
        target = root / "fixture" / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(REPO / name, target)

    def stub(name, script):
        path = root / "bin" / name
        path.write_text("#!/bin/sh\nset -eu\n" + script, encoding="utf-8")
        path.chmod(0o755)

    stub("curl", CURL)
    for manager in ("systemctl", "rc-service", "rc-update"):
        stub(manager, MANAGER)
    stub("dpkg", '[ "$*" = --print-architecture ]; cat /fixture/arch\n')
    stub("ip", "exit 1\n")
    stub("supervise-daemon", "exit 1\n")
    stub("findmnt", 'printf "%s\\n" /; if [ -f /fixture/mounts ]; then cat /fixture/mounts; fi\n')
    stub("apt-get", 'printf "apt-get %s\\n" "$*" >> /fixture/events\n')
    stub("sensible-editor", 'printf "edit %s\\n" "$*" >> /fixture/events\n')
    stub("sudo", r"""
printf 'sudo %s\n' "$*" >> /fixture/events
case "$1" in
    -e) shift 2; exec sensible-editor "$@" ;;
    --) shift; exec "$@" ;;
    *) exit 1 ;;
esac
""")
    (root / "etc/passwd").write_text("root:x:0:0:root:/root:/bin/sh\n")
    (root / "etc/group").write_text("root:x:0:\n")


@unittest.skipUnless(os.geteuid() == 0, "disposable chroots require root")
class InstallerTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory(prefix="sagent-installer-base-")
        cls.addClassCleanup(temp.cleanup)
        cls.base = Path(temp.name)
        build_base(cls.base)

    def fixture(self, manager="systemd", arch="amd64"):
        temp = tempfile.TemporaryDirectory(prefix="sagent-installer-test-")
        self.addCleanup(temp.cleanup)
        return Fixture(self.base, manager, arch, temp.name)

    def installed(self, fixture, *answers):
        code, output = fixture.run(*answers)
        self.assertEqual(code, 0, output)
        self.assertEqual((fixture.root / BINARY).stat().st_mode & 0o777, 0o755)
        self.assertEqual((fixture.root / STATE).stat().st_mode & 0o777, 0o700)
        self.assertEqual((fixture.root / ENV).stat().st_mode & 0o777, 0o600)
        self.assertEqual((fixture.root / fixture.service).stat().st_mode & 0o777,
                         0o644 if fixture.manager == "systemd" else 0o755)
        return output

    def test_download_progress(self):
        for mode in ("bar", "unknown", "redirect"):
            with self.subTest(mode=mode):
                fixture = self.fixture()
                fixture.throttled_release("1.2.3")
                if mode == "unknown":
                    fixture.write("fixture/unknown", "")
                code, output = fixture.run("n", "n", redirect=mode == "redirect")
                self.assertEqual(code, 0, output)
                if mode == "redirect":
                    output = fixture.read("fixture/stdout")
                    self.assertNotIn("\x1b", output)
                else:
                    self.assertIn("MB/s", output)
                    self.assertEqual("Downloading [" in output, mode == "bar")
                    for frame in re.findall(r"\x1b\[K([^\r\n]*MB/s)", output):
                        self.assertLess(len(frame), 80)
                prefix = fixture.read("fixture/SHA256SUMS")[:12]
                self.assertIn(f"{prefix}: Download complete  4.00MB", output)
                self.assertIn(f"{prefix}: Verification complete", output)

    def test_release_metadata_timeout(self):
        for endpoint, message, error in (
            ("latest", "Looking up the latest release", "Could not find the latest"),
            ("SHA256SUMS", "Downloading SHA256SUMS", "Could not download SHA256SUMS"),
        ):
            with self.subTest(endpoint=endpoint):
                fixture = self.fixture()
                fixture.write(f"fixture/timeout-{endpoint}", "")
                code, output = fixture.run()
                self.assertNotEqual(code, 0)
                self.assertIn(message, output)
                self.assertIn(error, output)
                request = fixture.read("fixture/downloads").splitlines()[-1]
                self.assertIn("--max-time 30", request)
                self.assertIn("--retry-max-time 45", request)
                self.assertEqual(fixture.events(), [])

    def test_bad_checksum_and_noninteractive_runs_leave_host_untouched(self):
        fixture = self.fixture()
        code, output = fixture.run(terminal=False)
        self.assertNotEqual(code, 0)
        self.assertIn("interactive terminal", output)
        fixture.write("fixture/release", "corrupted asset\n")
        (fixture.root / "bin/ip").unlink()
        code, output = fixture.run()
        self.assertNotEqual(code, 0)
        self.assertIn("failed SHA-256 verification", output)
        self.assertIn("Expected: sha256:", output)
        self.assertIn("Received: sha256:", output)
        self.assertFalse((fixture.root / BINARY).exists())
        self.assertFalse((fixture.root / "etc/sagent").exists())
        self.assertEqual(fixture.events(), [])

    def test_legacy_binary_uses_digest_for_version(self):
        fixture = self.fixture()
        legacy = "#!/bin/sh\nexit 2\n"
        fixture.write(BINARY, legacy, 0o755)
        code, output = fixture.run("n")
        self.assertEqual(code, 0, output)
        self.assertIn(f"Installed:  sha256:{hashlib.sha256(legacy.encode()).hexdigest()[:12]}", output)
        self.assertEqual(fixture.read(BINARY), legacy)

    def test_fresh_install_preserves_config_and_defaults_to_no_start(self):
        fixture = self.fixture("openrc", "arm64")
        fixture.write(CONFIG, "existing config\n", 0o600)
        fixture.write("fixture/fail-check", "")
        self.installed(fixture, "n", "", "", "")
        self.assertEqual(fixture.read(CONFIG), "existing config\n")
        self.assertEqual(fixture.events(), [
            "rc-service --resolve sagent",
            "check",
            "edit /etc/sagent/sagent.env /etc/sagent/sagent.toml",
            "check",
        ])
        self.assertFalse((fixture.root / "fixture/active").exists())
        self.assertFalse((fixture.root / "fixture/enabled").exists())
        self.assertIn("refs/tags/v1.2.3/openrc/sagent", fixture.read("fixture/downloads"))

    def test_lifecycle_with_both_managers(self):
        for manager, arch in (("systemd", "amd64"), ("openrc", "arm64")):
            with self.subTest(manager=manager):
                fixture = self.fixture(manager, arch)
                output = self.installed(fixture, "", "", "yes")
                label = "OpenRC" if manager == "openrc" else "systemd"
                self.assertIn(f"[INFO] [5/6] Installing {label} service", output)
                self.assertIn("Installation complete", output)
                self.assertIn(f"Digest: sha256:{hashlib.sha256(RELEASE.encode()).hexdigest()}", output)
                self.assertIn(f"https://github.com/quyxishi/sagent/releases/download/v1.2.3/sagent-linux-{arch}", output)
                self.assertIn("edit /etc/sagent/sagent.env /etc/sagent/sagent.toml", fixture.events())
                self.assertTrue((fixture.root / "fixture/active").exists())
                self.assertTrue((fixture.root / "fixture/enabled").exists())
                fixture.write(CONFIG, "operator config\n")
                fixture.write(ENV, "fixture only\n", 0o600)
                fixture.write(fixture.service, "operator service\n",
                              0o644 if manager == "systemd" else 0o755)
                fixture.write(f"{STATE}/rotation.json", '{"pending":null}\n', 0o600)
                fixture.write("etc/nginx/stream.conf", "unrelated\n")
                fixture.write("fixture/events", "")

                code, output = fixture.run()
                self.assertEqual(code, 0, output)
                self.assertIn("already up to date", output)
                self.assertEqual(fixture.events(), [])

                updated = RELEASE.replace("1.2.3", "1.2.4")
                fixture.write("bin/curl", fixture.read("bin/curl").replace("v1.2.3", "v1.2.4"), 0o755)
                fixture.set_release(updated)
                code, output = fixture.run("n")
                self.assertEqual(code, 0, output)
                self.assertEqual(fixture.read(BINARY), RELEASE)
                self.assertNotIn("restarted", fixture.events())
                self.assertIn("Installed:  v1.2.3", output)
                self.assertIn("Available:  v1.2.4", output)
                (fixture.root / "fixture/enabled").unlink()
                code, output = fixture.run("")
                self.assertEqual(code, 0, output)
                self.assertEqual(fixture.read(BINARY), updated)
                self.assertIn("Update complete", output)
                self.assertIn("v1.2.3 -> v1.2.4", output)
                self.assertEqual(fixture.events().count("restarted"), 1)
                self.assertFalse((fixture.root / "fixture/enabled").exists())

                (fixture.root / "fixture/active").unlink()
                fixture.set_release(RELEASE + "# v3\n")
                code, output = fixture.run("")
                self.assertEqual(code, 0, output)
                self.assertEqual(fixture.read(BINARY), RELEASE + "# v3\n")
                self.assertIn("Service:  inactive", output)
                self.assertEqual(fixture.events().count("restarted"), 1)
                self.assertFalse((fixture.root / "fixture/active").exists())
                self.assertEqual(fixture.read(fixture.service), "operator service\n")
                self.assertEqual(fixture.read(CONFIG), "operator config\n")
                self.assertEqual(fixture.read(ENV), "fixture only\n")
                self.assertEqual(fixture.read(f"{STATE}/rotation.json"), '{"pending":null}\n')

                code, output = fixture.run("", uninstall=True)
                self.assertEqual(code, 0, output)
                self.assertIn("Uninstall cancelled", output)
                self.assertTrue((fixture.root / BINARY).exists())

                if manager == "systemd":
                    fixture.write("fixture/enabled-runtime", "")
                else:
                    fixture.write("fixture/enabled", "")
                code, output = fixture.run("y", uninstall=True)
                self.assertEqual(code, 0, output)
                self.assertIn("Uninstall complete", output)
                for path in (BINARY, "etc/sagent", STATE, fixture.service):
                    self.assertFalse((fixture.root / path).exists(), path)
                self.assertEqual(fixture.read("etc/nginx/stream.conf"), "unrelated\n")
                self.assertFalse((fixture.root / "fixture/enabled").exists())
                self.assertFalse((fixture.root / "fixture/enabled-runtime").exists())

    def test_failed_restart_restores_binary_and_service(self):
        for manager in ("systemd", "openrc"):
            with self.subTest(manager=manager):
                fixture = self.fixture(manager)
                self.installed(fixture, "n", "y", "y")
                fixture.set_release(RELEASE + "# updated\n")
                fixture.write("fixture/fail-restart", "")
                code, output = fixture.run("y")
                self.assertNotEqual(code, 0)
                self.assertIn("Restored the previous binary", output)
                self.assertEqual(fixture.read(BINARY), RELEASE)
                self.assertTrue((fixture.root / "fixture/active").exists())
                self.assertFalse(list((fixture.root / "usr/local/bin").glob(".sagent-*")))

    def test_repair_incomplete_installation(self):
        for manager in ("systemd", "openrc"):
            with self.subTest(manager=manager):
                fixture = self.fixture(manager)
                (fixture.root / "usr/local/bin").rmdir()
                self.installed(fixture, "n", "n")
                fixture.write(CONFIG, "private settings\n", 0o600)
                (fixture.root / ENV).unlink()
                (fixture.root / fixture.service).unlink()
                code, output = fixture.run("n")
                self.assertEqual(code, 0, output)
                self.assertFalse((fixture.root / ENV).exists())
                code, output = fixture.run("y")
                self.assertEqual(code, 0, output)
                self.assertEqual(fixture.read(CONFIG), "private settings\n")
                self.assertTrue((fixture.root / ENV).exists())
                self.assertTrue((fixture.root / fixture.service).exists())
                self.assertFalse((fixture.root / "fixture/active").exists())

    def test_concurrent_installer_is_rejected(self):
        fixture = self.fixture()
        fd = os.open(fixture.root / "usr", os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX)
            code, output = fixture.run()
            self.assertNotEqual(code, 0)
            self.assertIn("Another sagent installer", output)
            self.assertFalse((fixture.root / BINARY).exists())
        finally:
            os.close(fd)

    def test_uninstall_missing_definition_does_not_remove_active_service(self):
        for manager in ("systemd", "openrc"):
            with self.subTest(manager=manager):
                fixture = self.fixture(manager)
                self.installed(fixture, "n", "y", "y")
                (fixture.root / fixture.service).unlink()
                if manager == "openrc":
                    fixture.write("run/openrc/started/sagent", "")
                code, output = fixture.run("y", uninstall=True)
                self.assertNotEqual(code, 0, output)
                self.assertTrue((fixture.root / BINARY).exists())
                self.assertTrue((fixture.root / ENV).exists())

    def test_incompatible_binary_leaves_running_installation_in_place(self):
        fixture = self.fixture()
        self.installed(fixture, "n", "y", "y")
        fixture.set_release("#!/bin/sh\nexit 127\n")
        code, output = fixture.run("y")
        self.assertNotEqual(code, 0)
        self.assertIn("cannot run on this host", output)
        self.assertEqual(fixture.read(BINARY), RELEASE)
        self.assertTrue((fixture.root / "fixture/active").exists())
        self.assertNotIn("restarted", fixture.events())
        self.assertFalse(list((fixture.root / "usr/local/bin").glob(".sagent-*")))

    def test_uninstall_preserves_pending_unreadable_or_contested_state(self):
        fixture = self.fixture()
        self.installed(fixture, "n", "n")
        for journal in ('{"pending":{}}', '{"pending":null}\n{"pending":null}', "bad json"):
            fixture.write(f"{STATE}/rotation.json", journal, 0o600)
            code, output = fixture.run("yes", uninstall=True)
            self.assertNotEqual(code, 0)
            self.assertIn("pending rotation", output)
            self.assertTrue((fixture.root / BINARY).exists())
            self.assertEqual(fixture.read(f"{STATE}/rotation.json"), journal)
        self.assertNotIn("systemctl stop sagent.service", fixture.events())

        fixture.write(f"{STATE}/rotation.json", '{"pending":null}', 0o600)
        fixture.write("fixture/pending-on-stop", "")
        code, output = fixture.run("yes", uninstall=True)
        self.assertNotEqual(code, 0)
        self.assertIn("pending rotation", output)
        self.assertEqual(fixture.read(f"{STATE}/rotation.json"), '{"pending":{}}\n')
        self.assertNotIn("systemctl --no-reload disable sagent.service", fixture.events())
        (fixture.root / "fixture/pending-on-stop").unlink()

        fixture.write(f"{STATE}/rotation.json", '{"pending":null}', 0o600)
        with (fixture.root / STATE / "rotation.lock").open("w") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            code, output = fixture.run("yes", uninstall=True)
        self.assertNotEqual(code, 0)
        self.assertIn("holds the rotation lock", output)
        self.assertTrue((fixture.root / BINARY).exists())

    def test_uninstall_checks_mounts_symlinks_and_service_stop(self):
        fixture = self.fixture("openrc")
        self.installed(fixture, "n", "n")
        fixture.write("fixture/mounts", "/etc/sagent/custom\\x20mount\n")
        code, output = fixture.run("yes", uninstall=True)
        self.assertNotEqual(code, 0)
        self.assertIn("Unmount filesystems", output)
        (fixture.root / "fixture/mounts").unlink()
        config = fixture.root / "etc/sagent"
        config.rename(fixture.root / "etc/keep")
        config.symlink_to("/etc/keep")
        code, output = fixture.run("yes", uninstall=True)
        self.assertNotEqual(code, 0)
        self.assertIn("Expected a real directory", output)
        config.unlink()
        (fixture.root / "etc/keep").rename(config)
        fixture.write("fixture/fail-stop", "")
        code, output = fixture.run("yes", uninstall=True)
        self.assertNotEqual(code, 0)
        self.assertIn("Could not stop", output)
        self.assertTrue((fixture.root / BINARY).exists())
        (fixture.root / "fixture/fail-stop").unlink()
        fixture.write("fixture/still-active", "")
        fixture.write("fixture/active", "")
        code, output = fixture.run("yes", uninstall=True)
        self.assertNotEqual(code, 0)
        self.assertIn("Cannot confirm that sagent stopped", output)
        self.assertTrue((fixture.root / ENV).exists())
        self.assertNotIn("rc-update show", fixture.events())

    def test_sudo_and_dependency_setup_follow_verification(self):
        fixture = self.fixture()
        (fixture.root / "bin/ip").unlink()
        fixture.write("bin/id", "#!/bin/sh\nprintf '%s\\n' 1000\n", 0o755)
        self.installed(fixture, "", "n")
        self.assertEqual(fixture.events()[0], "sudo -- test -d /")
        self.assertIn("apt-get install -y -- iproute2", fixture.events())
        self.assertIn("sudo -e -- /etc/sagent/sagent.env /etc/sagent/sagent.toml",
                      fixture.events())


if __name__ == "__main__":
    unittest.main()
