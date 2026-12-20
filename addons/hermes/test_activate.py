"""Filesystem fixtures with no interaction with the service manager or host accounts."""

from contextlib import ExitStack
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import call, patch

import activate


class DirectoryTests(unittest.TestCase):
    def test_worker_mounts_only_its_socket_directory_from_the_host_run_tree(self):
        lines = Path(__file__).with_name(activate.UNIT.name).read_text().splitlines()
        mounts = [line for line in lines if line.startswith(
            ("TemporaryFileSystem=", "BindPaths=", "BindReadOnlyPaths="))]
        self.assertCountEqual(mounts, ["TemporaryFileSystem=/run:ro",
                                       "BindPaths=" + str(activate.SOCKET.parent)])
        self.assertIn("RuntimeDirectory=" + activate.SOCKET.parent.name, lines)
        self.assertIn("PrivateNetwork=yes", lines)
        for line in lines:
            if line.startswith("InaccessiblePaths="):
                self.assertNotIn("/run/", line)

    def test_creates_missing_directory_and_checks_every_ancestor(self):
        with tempfile.TemporaryDirectory() as root:
            target = Path(root) / "xpanel-api.service.d" / "70-xpanel-hermes.conf"
            with patch.object(activate, "DROP", target), patch.object(activate, "trusted") as guard:
                activate.prepare_drop_in()
                guard.assert_called_once_with(target.parent)
                self.assertEqual(target.parent.stat().st_mode & 0o022, 0)
                self.assertFalse(target.exists())
            for mode, uid in [(0o40775, 0), (0o40757, 0), (0o40755, 11), (0o120777, 0)]:
                with patch.object(Path, "lstat", return_value=SimpleNamespace(st_mode=mode, st_uid=uid)):
                    with self.assertRaises(ValueError):
                        activate.trusted(target.parent)


class ActivationTests(unittest.TestCase):
    def setUp(self):
        stack = ExitStack()
        self.addCleanup(stack.close)
        base = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        unit = base / "units" / "xpanel-hermes.service"
        unit.parent.mkdir()
        (base / unit.name).write_text("service template")
        stack.enter_context(patch.multiple(activate, BASE=base, UNIT=unit, PANEL=base / "panel",
                                          FLAGS=base / "actions.env", DROP=base / "managed.conf"))
        for name in ("trusted", "check_runtime", "accounts", "control", "ready", "run"):
            setattr(self, name, stack.enter_context(patch.object(activate, name)))
        self.accounts.return_value = (None, None)
        self.control.side_effect = self.properties
        self.actions = "hermes-review,linux-health,analyze-logs"

    @staticmethod
    def properties(*args):
        if args[0] == "show":
            return {"LoadState": b"not-found", "PrivateNetwork": b"yes",
                    "NoNewPrivileges": b"yes", "User": b"xpanel-hermes", "Group": b"xpanel",
                    "FragmentPath": str(activate.UNIT).encode()}[args[2]]
        return b""

    def test_explicit_grants_do_not_trigger_discovery(self):
        for invalid in ("", "linux-health", "hermes-review,*", "hermes-review,",
                        "hermes-review,hermes-review", "hermes-review\nOTHER=1",
                        "hermes-review,restart:*.service", "hermes-review,run X"):
            with self.assertRaises(ValueError):
                activate.enable(invalid)
        self.control.assert_not_called()
        activate.enable("hermes-review", "approval")
        self.assertEqual(activate.FLAGS.read_text(),
                         "XPANEL_OPS_ASSISTANT=1\nXPANEL_OPS_ACTIONS=hermes-review\n")
        activate.disable()
        self.run.assert_not_called()

    def test_grant_cap_rejects_overflow_without_truncating_the_list(self):
        grants = ",".join(["hermes-review"] + [f"restart:test-{i}.service" for i in range(95)])
        self.assertEqual(activate.flags(grants), "XPANEL_OPS_ASSISTANT=1\n"
                         "XPANEL_OPS_DEFAULT_MODE=automatic\nXPANEL_OPS_ACTIONS=" + grants + "\n")
        with self.assertRaises(ValueError):
            activate.enable(grants + ",linux-health")
        with self.assertRaises(ValueError):
            activate.enable(grants, "invalid")
        self.control.assert_not_called()

    def discovery(self):
        release = activate.PANEL / "releases" / "sample"
        api = release / "rust/bin/xpanel-api"
        cli = activate.PANEL / "bin/xwhmapi"
        for tool in (api, cli):
            tool.parent.mkdir(parents=True)
            tool.touch(mode=0o755)
        (activate.PANEL / "current").symlink_to(release)
        return api, cli

    def test_default_snapshots_only_current_permissions_and_never_rediscovers_on_retirement(self):
        api, cli = self.discovery()
        units = [
            {"unit": "nginx.service", "active": "inactive", "load": "loaded",
             "boot": "disabled", "restart": True, "bootEditable": True},
            {"unit": "chrony.service", "active": "failed", "load": "loaded",
             "boot": "enabled", "restart": True, "bootEditable": False},
            {"unit": "other.service", "load": "loaded", "restart": False, "bootEditable": False},
        ]
        self.run.side_effect = [json.dumps(self.actions.split(",")),
                                json.dumps({"status": 200, "data": {"state": "read", "manage": True, "units": units}})]
        link = SimpleNamespace(st_uid=0, st_mode=0o120777)
        with patch.object(Path, "lstat", return_value=link), patch.object(activate.os, "access", return_value=True):
            activate.enable()
        self.trusted.assert_has_calls([call(activate.PANEL), call(api), call(cli)])
        self.assertEqual(activate.FLAGS.read_text(), "XPANEL_OPS_ASSISTANT=1\nXPANEL_OPS_DEFAULT_MODE=automatic\n"
                         "XPANEL_OPS_ACTIONS=" + self.actions + ",restart:nginx.service,enable:nginx.service,"
                         "disable:nginx.service,restart:chrony.service\n")
        activate.disable()
        self.assertEqual(self.run.call_args_list, [
            call(str(api), "--list-ops-actions"), call(str(cli), "GET", "/api/server/service-manager")])

    def test_refuses_untrusted_release_and_ambiguous_permissions_before_installation(self):
        self.discovery()
        with patch.object(Path, "lstat", return_value=SimpleNamespace(st_uid=11, st_mode=0o120777)):
            with self.assertRaises(ValueError):
                activate.enable()
        self.run.assert_not_called()
        row = {"unit": "nginx.service", "load": "loaded", "restart": True, "bootEditable": False}
        data = {"state": "read", "manage": True, "units": [row]}
        ok = {"status": 200, "data": data}
        fixed = ["hermes-review"]
        link = SimpleNamespace(st_uid=0, st_mode=0o120777)
        cases = [
            ([], ok), (["hermes-review,backup"], ok), (fixed, {**ok, "status": 503}),
            (fixed, {**ok, "data": {**data, "state": "unavailable"}}),
            (fixed, {**ok, "data": {**data, "manage": 1}}),
        ]
        for edits in [{"restart": 1}, {"unit": "alias.service,backup,nginx.service"},
                      {"load": None}, {"bootEditable": True, "boot": "static"}]:
            cases.append((fixed, {**ok, "data": {**data, "units": [{**row, **edits}]}}))
        with patch.object(Path, "lstat", return_value=link), patch.object(activate.os, "access", return_value=True):
            for catalog, result in cases:
                self.run.side_effect = [json.dumps(catalog), json.dumps(result)]
                with self.subTest(catalog=catalog, result=result), self.assertRaises(ValueError):
                    activate.enable()
        self.control.assert_not_called()
        self.accounts.assert_not_called()

    def test_rejects_noncanonical_mode_or_edits_before_retiring_any_files(self):
        activate.enable(self.actions)
        settings = activate.FLAGS.read_bytes()
        self.control.reset_mock()
        for value in [settings + b"OTHER=1\n", settings + b"\n", settings.replace(b"\n", b"\r\n"),
                      settings.replace(b"automatic", b"approval"), settings.replace(b"automatic", b"other"),
                      settings.replace(b"hermes-review", b"*"), settings + settings]:
            activate.FLAGS.write_bytes(value)
            with self.assertRaises(ValueError):
                activate.disable()
            self.assertTrue(all(path.exists() for path in (activate.DROP, activate.UNIT, activate.FLAGS)))
            self.assertEqual(activate.FLAGS.read_bytes(), value)
        self.control.assert_not_called()

    def test_readiness_precedes_the_drop_in_and_disable_preserves_all_files(self):
        self.ready.side_effect = lambda *_: self.assertFalse(activate.DROP.exists())
        activate.enable(self.actions)
        self.ready.assert_called_once()
        expected = {p.name: p.read_bytes() for p in (activate.DROP, activate.UNIT, activate.FLAGS)}
        self.assertEqual(activate.FLAGS.read_text(), activate.flags(self.actions))
        self.assertEqual(activate.FLAGS.stat().st_mode & 0o777, 0o600)
        activate.disable()
        self.assertFalse(activate.DROP.exists())
        folder, = activate.BASE.glob("hermes-retired-*")
        self.assertEqual({p.name: p.read_bytes() for p in folder.iterdir()}, expected)

    def test_unavailable_worker_cannot_enable_or_restart_the_api(self):
        self.ready.side_effect = ValueError("unavailable")
        with self.assertRaises(ValueError):
            activate.enable(self.actions)
        for path in (activate.UNIT, activate.FLAGS, activate.DROP):
            self.assertFalse(path.exists())
        self.assertFalse(any(c.args[0] == "restart" for c in self.control.call_args_list))
        self.control.assert_called_with("stop", activate.UNIT.name)

    def test_unisolated_worker_cannot_start(self):
        self.control.side_effect = lambda *a: b"no" if "PrivateNetwork" in a else self.properties(*a)
        with self.assertRaises(ValueError):
            activate.enable(self.actions)
        self.assertFalse(any(c.args[0] == "start" for c in self.control.call_args_list))

    def test_failed_api_activation_restarts_with_the_previous_configuration(self):
        decisions = []

        def control(*args):
            if args[0] == "restart":
                decisions.append(activate.DROP.exists())
                if len(decisions) == 1:
                    raise ValueError("restart failed")
            return self.properties(*args)

        self.control.side_effect = control
        with self.assertRaises(ValueError):
            activate.enable(self.actions)
        self.assertEqual(decisions, [True, False])

    def test_does_not_replace_or_retire_edited_files(self):
        activate.DROP.write_text("external")
        with self.assertRaises(ValueError):
            activate.enable(self.actions)
        activate.FLAGS.write_text(activate.flags(self.actions))
        activate.UNIT.write_text("service template")
        with self.assertRaises(ValueError):
            activate.disable()
        self.assertEqual(activate.DROP.read_text(), "external")


if __name__ == "__main__":
    unittest.main()
