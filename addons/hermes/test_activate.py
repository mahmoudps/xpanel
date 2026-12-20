"""Filesystem fixtures with no interaction with the service manager or host accounts."""

from contextlib import ExitStack
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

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
        stack.enter_context(patch.multiple(activate, BASE=base, UNIT=unit,
                                          FLAGS=base / "actions.env", DROP=base / "managed.conf"))
        for name in ("trusted", "check_runtime", "accounts", "control", "ready"):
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

    def test_requires_exact_opt_in_and_never_extends_requested_grants(self):
        for invalid in ("", "linux-health", "hermes-review,*", "hermes-review,",
                        "hermes-review,hermes-review", "hermes-review\nOTHER=1",
                        "hermes-review,restart:*.service", "hermes-review,run X"):
            with self.assertRaises(ValueError):
                activate.enable(invalid)
        self.control.assert_not_called()
        self.assertEqual(activate.flags("hermes-review"),
                         "XPANEL_OPS_ASSISTANT=1\nXPANEL_OPS_ACTIONS=hermes-review\n")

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
