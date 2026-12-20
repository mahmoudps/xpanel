"""Give Hermes its actions on this server, or take them back."""

import argparse
import fcntl
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import time

BASE = Path("/usr/local/lib/xpanel-hermes")
PANEL = Path("/opt/xpanel")
SYSTEM = Path("/etc/systemd/system")
API = "xpanel-api.service"
DROP = SYSTEM / (API + ".d") / "70-xpanel-hermes.conf"
FLAGS = Path("/etc/xpanel/hermes-actions.env")
ENV = {"PATH": "/usr/sbin:/usr/bin:/sbin:/bin", "LC_ALL": "C"}
DROP_IN = "[Service]\nEnvironmentFile=/etc/xpanel/hermes-actions.env\n"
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


def retire(paths):
    # Move managed files intact, including partial installations, without replacing anything.
    destination = FLAGS.parent / ("hermes-retired-" + str(time.time_ns()))
    destination.mkdir(mode=0o700)
    for path in paths:
        path.rename(destination / path.name)


def enable(actions=None, default_mode="automatic"):
    settings = flags(action_snapshot() if actions is None else actions, default_mode)
    control("is-active", "--quiet", API)
    require(not any(os.path.lexists(p) for p in (FLAGS, DROP)), "existing integration files")
    created = []
    try:
        for path, data in [(FLAGS, settings), (DROP, DROP_IN)]:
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
            retire(created)
            control("daemon-reload")
            if DROP in created:
                control("restart", API)
        raise


def verify():
    """The saved grants, when both files are exactly what this tool wrote."""
    for path in (FLAGS, DROP):
        trusted(path)
        require(path.is_file(), "missing managed file")
    settings = FLAGS.read_bytes().decode("ascii")
    actions = settings.partition("XPANEL_OPS_ACTIONS=")[2].removesuffix("\n")
    require(DROP.read_bytes() == DROP_IN.encode()
            and settings in (flags(actions, "approval"), flags(actions, "automatic")),
            "integration changed, review before retiring")
    return actions.split(",")


def disable():
    verify()
    retire([DROP, FLAGS])
    control("daemon-reload")
    control("restart", API)
    control("is-active", "--quiet", API)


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
    for command in ("disable", "status"):
        commands.add_parser(command)
    args = parser.parse_args()
    require(Path(__file__) == BASE / "activate.py", "run the installed tool by absolute path")
    trusted(BASE / "activate.py")
    require(os.geteuid() == 0, "root required")
    os.umask(0o077)
    trusted(SYSTEM)
    trusted(FLAGS.parent)
    if args.command == "status":
        actions = verify()
        control("is-active", "--quiet", API)
        print(f"Hermes has {len(actions)} actions. Their policies and history are in xWHM.")
        return
    with open(SYSTEM / ".xpanel-hermes.lock", "a", opener=lambda p, f: os.open(p, f | os.O_NOFOLLOW, 0o600)) as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        if args.command == "enable":
            prepare_drop_in()
            enable(args.actions, args.default_mode)
            print("Hermes has its actions. Connect an AI provider in xWHM and check the policies there.")
        else:
            disable()
            print("Hermes has no actions any more. The two files were moved, not deleted.")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, KeyError, OSError, subprocess.SubprocessError):
        sys.exit("Hermes integration failed. Check identity, paths, units and recovery state.")
