"""Install or retire only the optional, locally provisioned systemd integration."""

import argparse
import fcntl
import grp
import json
import os
from pathlib import Path
import pwd
import re
import socket
import stat
import struct
import subprocess
import sys
import time

BASE = Path("/usr/local/lib/xpanel-hermes")
PANEL = Path("/opt/xpanel")
SYSTEM = Path("/etc/systemd/system")
API = "xpanel-api.service"
NAME = "xpanel-hermes"
UNIT = SYSTEM / (NAME + ".service")
DROP = SYSTEM / (API + ".d") / "70-xpanel-hermes.conf"
FLAGS = Path("/etc/xpanel/hermes-actions.env")
SOCKET = Path("/run/xpanel-hermes/agent.sock")
ENV = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"}
DROP_IN = ("[Unit]\nWants=xpanel-hermes.service\n"
           "[Service]\nEnvironmentFile=/etc/xpanel/hermes-actions.env\n")
SYSTEMCTL = "/usr/bin/systemctl"


def require(ok, reason):
    if not ok:
        raise ValueError(reason)


def flags(actions, default_mode="automatic"):
    require(default_mode in ("automatic", "approval"), "invalid initial mode")
    ids = actions.split(",")
    require("hermes-review" in ids and len(ids) == len(set(ids)) <= 96
            and all(len(x) <= 144 and re.fullmatch(r"[a-z][a-z-]+(?::[A-Za-z0-9][A-Za-z0-9._@-]{0,127})?", x)
                    and ".." not in x for x in ids), "provide explicit action identifiers")
    # The Rust grant parser remains authoritative and rejects unknown operations.
    mode = "XPANEL_OPS_DEFAULT_MODE=automatic\n" if default_mode == "automatic" else ""
    return "XPANEL_OPS_ASSISTANT=1\n" + mode + "XPANEL_OPS_ACTIONS=" + actions + "\n"


def trusted(path):
    for item in (path, *path.parents):
        st = item.lstat()
        require(st.st_uid == 0 and not st.st_mode & 0o022 and not stat.S_ISLNK(st.st_mode),
                "unsafe installation path")


def check_runtime():
    for path in (BASE / "worker.py", BASE / UNIT.name, BASE / "model.gguf",
                 BASE / "llama-server", BASE / "venv/bin/python"):
        if path.name == "python":
            trusted(path.parent)
            path = path.resolve(strict=True)
        trusted(path)
        require(path.is_file() and path.stat().st_size, "missing local component")
    # Include the imported Python packages and model libraries in the trust boundary.
    for path in BASE.rglob("*"):
        info = path.lstat()
        if stat.S_ISLNK(info.st_mode):
            trusted(path.resolve(strict=True))
        else:
            require(info.st_uid == 0 and not info.st_mode & 0o022
                    and (stat.S_ISDIR(info.st_mode) or stat.S_ISREG(info.st_mode)),
                    "unsafe runtime contents")


def run(*args, **kwargs):
    return subprocess.run(args, check=True, timeout=60, env=ENV, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, **kwargs).stdout.strip()


def control(*args):
    return run(SYSTEMCTL, *args)


def action_snapshot():
    # Lifecycle owns the one allowed symlink. Pin its release before executing either tool.
    trusted(PANEL)
    current = PANEL / "current"
    info = current.lstat()
    require(info.st_uid == 0 and stat.S_ISLNK(info.st_mode), "unexpected release link")
    release = Path(os.readlink(current))
    require(release.parent == PANEL / "releases" and release.name != "..", "unexpected release")
    api = release / "rust/bin/xpanel-api"
    cli = PANEL / "bin/xwhmapi"
    for path in (api, cli):
        trusted(path)
        require(path.is_file() and os.access(path, os.X_OK), "missing panel tool")

    actions = json.loads(run(str(api), "--list-ops-actions"))
    require(isinstance(actions, list) and all(isinstance(a, str) and "," not in a for a in actions),
            "invalid action catalogue")
    reply = json.loads(run(str(cli), "GET", "/api/server/service-manager"))
    require(isinstance(reply, dict) and reply.get("status") == 200, "service list unavailable")
    data = reply.get("data")
    require(isinstance(data, dict) and data.get("state") == "read" and data.get("manage") is True
            and isinstance(data.get("units"), list), "service list unavailable")
    for row in data["units"]:
        require(isinstance(row, dict) and isinstance(row.get("restart"), bool)
                and isinstance(row.get("bootEditable"), bool), "invalid service permissions")
        if not (row["restart"] or row["bootEditable"]):
            continue
        unit = row.get("unit")
        require(row.get("load") == "loaded" and isinstance(unit, str)
                and unit.endswith(".service") and "," not in unit, "invalid controllable service")
        if row["restart"]:
            actions.append("restart:" + unit)
        if row["bootEditable"]:
            require(row.get("boot") in ("enabled", "disabled"), "invalid service boot state")
            actions.extend(("enable:" + unit, "disable:" + unit))
    return ",".join(actions)


def accounts(create=False):
    api = pwd.getpwnam("xpanel")
    gid = grp.getgrnam("xpanel").gr_gid
    require(api.pw_uid > 0 and api.pw_gid == gid > 0, "unexpected API identity")
    try:
        user = pwd.getpwnam(NAME)
    except KeyError:
        require(create, "missing worker account")
        run("/usr/sbin/useradd", "--system", "--gid", "xpanel", "--home-dir", "/nonexistent",
            "--shell", "/usr/sbin/nologin", "--no-create-home", NAME)
        user = pwd.getpwnam(NAME)
    require(user.pw_uid not in (0, api.pw_uid) and user.pw_gid == gid
            and set(os.getgrouplist(NAME, gid)) == {gid}
            and user.pw_shell in ("/usr/sbin/nologin", "/sbin/nologin"),
            "unexpected worker identity")
    return api, user


def probe():
    api, worker = accounts()
    require(os.geteuid() == api.pw_uid and os.getegid() == api.pw_gid, "unexpected probe identity")
    directory = SOCKET.parent.lstat()
    endpoint = SOCKET.lstat()
    require(stat.S_ISDIR(directory.st_mode) and stat.S_IMODE(directory.st_mode) == 0o750
            and stat.S_ISSOCK(endpoint.st_mode) and stat.S_IMODE(endpoint.st_mode) == 0o660
            and endpoint.st_nlink == 1
            and directory.st_uid == endpoint.st_uid == worker.pw_uid
            and directory.st_gid == endpoint.st_gid == api.pw_gid, "unsafe worker socket")
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(2)
        conn.connect(str(SOCKET))
        _, uid, gid = struct.unpack("3i", conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        require((uid, gid) == (worker.pw_uid, worker.pw_gid), "unexpected worker peer")
        conn.sendall(b'{"health":true}\n')
        conn.shutdown(socket.SHUT_WR)
        with conn.makefile("rb") as reader:
            require(reader.read(64) == b'{"ready":true}\n', "worker not ready")


def ready(api, seconds):
    end = time.monotonic() + seconds
    while True:
        try:
            run("/usr/bin/python3", "-I", "-B", str(BASE / "activate.py"), "probe",
                user=api.pw_uid, group=api.pw_gid, extra_groups=[])
            return
        except subprocess.CalledProcessError:
            require(time.monotonic() < end, "worker readiness failed")
            time.sleep(1)


def retire(paths):
    # Move managed files intact, including partial installations, without replacing anything.
    destination = FLAGS.parent / ("hermes-retired-" + str(time.time_ns()))
    destination.mkdir(mode=0o700)
    for path in paths:
        path.rename(destination / path.name)


def verify_service():
    for prop, expected in (("User", NAME), ("Group", "xpanel"), ("PrivateNetwork", "yes"),
                           ("NoNewPrivileges", "yes"), ("FragmentPath", str(UNIT))):
        require(control("show", "-p", prop, "--value", UNIT.name) == expected.encode(),
                "unexpected worker service configuration")


def enable(actions=None, default_mode="automatic"):
    settings = flags(action_snapshot() if actions is None else actions, default_mode)
    check_runtime()
    control("is-active", "--quiet", API)
    require(control("show", "-p", "LoadState", "--value", UNIT.name) == b"not-found",
            "existing worker service")
    require(all(not os.path.lexists(p) for p in (UNIT, FLAGS, DROP)), "existing integration files")
    api, _ = accounts(create=True)
    created = []
    try:
        for path, data in [(UNIT, (BASE / UNIT.name).read_text()), (FLAGS, settings), (DROP, DROP_IN)]:
            if path == DROP:
                control("daemon-reload")
                verify_service()
                control("start", UNIT.name)
                ready(api, 115)
            with path.open("x", encoding="ascii") as output:
                created.insert(0, path)
                output.write(data)
                output.flush()
                os.fchmod(output.fileno(), 0o644 if path != FLAGS else 0o600)
                os.fsync(output.fileno())
        control("daemon-reload")
        control("restart", API)
        control("is-active", "--quiet", API)
    except BaseException:
        if created:
            try:
                retire(created)
                control("daemon-reload")
                if DROP in created:
                    control("restart", API)
            finally:
                control("stop", UNIT.name)
        raise


def disable():
    for path in (UNIT, FLAGS, DROP, BASE / UNIT.name):
        trusted(path)
        require(path.is_file(), "missing managed file")
    settings = FLAGS.read_bytes().decode("ascii")
    actions = settings.partition("XPANEL_OPS_ACTIONS=")[2].removesuffix("\n")
    require(UNIT.read_bytes() == (BASE / UNIT.name).read_bytes() and DROP.read_bytes() == DROP_IN.encode()
            and settings in (flags(actions, "approval"), flags(actions, "automatic")),
            "integration changed, review before retiring")
    retire([DROP, FLAGS, UNIT])
    try:
        control("daemon-reload")
        control("restart", API)
        control("is-active", "--quiet", API)
    finally:
        control("stop", UNIT.name)


def prepare_drop_in():
    # The system unit directory was checked before acquiring the installation lock.
    # Leave existing permissions untouched. Only systemd needs to traverse the directory.
    DROP.parent.mkdir(mode=0o755, exist_ok=True)
    trusted(DROP.parent)
    require(DROP.parent.is_dir(), "unexpected unit directory")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    start = commands.add_parser("enable")
    start.add_argument("--actions", help="comma-separated grants including hermes-review "
                       "(default: all current operations and controllable services)")
    start.add_argument("--default-mode", choices=("automatic", "approval"), default="automatic",
                       help="initial policy for grants without saved rules (default: automatic)")
    for command in ("disable", "status", "probe"):
        commands.add_parser(command)
    args = parser.parse_args()
    require(Path(__file__) == BASE / "activate.py", "run the installed tool by absolute path")
    trusted(BASE / "activate.py")
    if args.command == "probe":
        probe()
        return
    require(os.geteuid() == 0, "root required")
    os.umask(0o077)
    trusted(SYSTEM)
    trusted(FLAGS.parent)
    if args.command == "status":
        verify_service()
        control("is-active", "--quiet", UNIT.name)
        control("is-active", "--quiet", API)
        ready(accounts()[0], 0)
        print("Local model responded. Verify grants and review history separately in xWHM.")
        return
    with open(SYSTEM / ".xpanel-hermes.lock", "a", opener=lambda p, f: os.open(p, f | os.O_NOFOLLOW, 0o600)) as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.command == "enable":
            prepare_drop_in()
            enable(args.actions, args.default_mode)
            print("Local worker started. Verify grants and saved policies in xWHM.")
        else:
            disable()
            print("Integration retired. Verify the prior API configuration.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.SubprocessError):
        sys.exit("Hermes integration failed. Check identity, paths, units and recovery state.")
