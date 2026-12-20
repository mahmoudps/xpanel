"""Contract checks and an opt-in real Hermes turn over a private Unix connection."""

import json
import os
from pathlib import Path
import re
import socket
import subprocess
import time
import unittest
from unittest.mock import patch

import worker

REPORT = {
    "summary": {"measuredAt": 1800000000, "diskPercent": 95, "memoryPercent": 39,
                "apiResponding": True, "agentListening": True, "backupAt": None},
    "host": {"logicalCpus": 4, "failedServices": 1, "missingMetrics": 17},
    "actions": ["linux-health", "analyze-logs"],
    "effects": ["approval", "automatic"],
    "signals": {"mail-check": {"deferred": 1, "ageSeconds": 20}},
    "language": "ar",
}


class WorkerTests(unittest.TestCase):
    def test_only_bounded_numeric_input_and_fixed_names(self):
        message = json.loads(worker.prompt(REPORT))
        self.assertEqual(message["actions"], {
            "0": ["linux-health", "approval"],
            "1": ["analyze-logs", "automatic"],
        })
        self.assertEqual(message["signals"], REPORT["signals"])
        for delta in [{"log": "unexpected"}, {"summary": {"raw": "data"}},
                      {"host": {"address": "private"}}, {"actions": ["one;two"]},
                      {"signals": {"analyze-logs": {"raw": "data"}}},
                      {"signals": {"flood-check": {"tcpRate": -1}}},
                      {"effects": ["automatic"]}, {"effects": ["approval", "execute"]},
                      {"language": "system"}]:
            with self.assertRaises(ValueError):
                worker.prompt({**REPORT, **delta})

    def test_supports_96_choices_and_rejects_an_oversized_catalogue(self):
        actions = [f"restart:test-{i}.service" for i in range(96)]
        effects = ["review", "approval", "automatic"] * 32
        message = worker.prompt({**REPORT, "actions": actions, "effects": effects})
        self.assertLess(len(message.encode()), 5000)
        facts = json.loads(message)
        self.assertEqual(facts["actions"], {
            str(i): [action, effects[i]] for i, action in enumerate(actions)
        })
        with self.assertRaises(ValueError):
            worker.prompt({**REPORT, "actions": actions + ["linux-health"], "effects": effects + ["approval"]})

    def test_model_grammar_allows_only_offered_numbers_and_a_bounded_text(self):
        schema = worker.reply_format(2)["json_schema"]["schema"]
        self.assertEqual(schema["properties"]["choice"], {"enum": [None, 0, 1]})
        self.assertEqual(schema["required"], ["text", "choice"])
        self.assertFalse(schema["additionalProperties"])
        prose = re.compile(schema["properties"]["text"]["pattern"])
        for text in ("Disk is 95% full; check /var (0 backups).", "\u0627\u0644\u0642\u0631\u0635 95%\u060c \u0631\u0627\u062c\u0639 analyze-logs."):
            self.assertRegex(text, prose)
        # An escape costs more tokens than the characters the token limit is made for.
        for text in ("", " x", '"x"', "a\\b", "a\nb", "a\u200fb", "\u4e2d", "x" * (worker.TEXT_CHARACTERS + 1)):
            self.assertNotRegex(text, prose)
        command = worker.model_command("llama-server", "model.gguf")
        self.assertGreaterEqual(int(command[command.index("--n-predict") + 1]), 2 * worker.TEXT_CHARACTERS + 64)
        # The longest Arabic text the grammar allows must pass the byte limit of the reply.
        longest = "\u0636" * worker.TEXT_CHARACTERS
        self.assertRegex(longest, prose)
        worker.answer(json.dumps({"text": longest, "choice": 1}), 2)

    def test_a_text_that_reached_the_limit_ends_with_its_last_whole_sentence(self):
        def kept(text):
            return json.loads(worker.answer(json.dumps({"text": text, "choice": None}), 0))["text"]
        cut = "Load is 1.5. Disk is full. " + "x" * worker.TEXT_CHARACTERS
        self.assertEqual(kept(cut[:worker.TEXT_CHARACTERS]), "Load is 1.5. Disk is full.")
        self.assertEqual(kept("Disk is full. Check it"), "Disk is full. Check it")

    def test_refuses_ambiguous_or_executable_responses(self):
        for raw in ['{"text":"x","choice":0,"command":"extra"}',
                    '{"text":"x","choice":1,"choice":0}',
                    '{"text":"x","choice":true}', '{"text":"x","choice":"0"}',
                    '{"text":"x","choice":-1}', '{"text":"x","choice":2}',
                    '{"text":"x\\n","choice":0}', '{"text":"x\\u202e","choice":null}',
                    '{"text":"","choice":null}', '{"choice":null}',
                    json.dumps({"text": "ض" * 1025, "choice": None})]:
            with self.assertRaises(ValueError):
                worker.answer(raw, 2)
        reply = worker.answer('{"text":"Review the queue","choice":null}', 2)
        self.assertEqual(reply.count(b"\n"), 1)
        self.assertIsNone(json.loads(reply)["choice"])

    def test_different_peer_never_reaches_inference(self):
        client, server = socket.socketpair()
        with client, server:
            worker.handle(server, os.getuid() + 1)
            server.shutdown(socket.SHUT_WR)
            self.assertEqual(client.recv(1), b"")

    def test_health_never_runs_inference_or_accepts_a_choice(self):
        for ready in (True, False):
            client, server = socket.socketpair()
            with client, server, patch.object(worker, "healthy", return_value=ready), \
                    patch.object(worker, "evaluate") as evaluate:
                client.sendall(b'{"health":true}\n')
                client.shutdown(socket.SHUT_WR)
                worker.handle(server, os.getuid())
                server.shutdown(socket.SHUT_WR)
                self.assertEqual(client.recv(64), b'{"ready":true}\n' if ready else b"")
                evaluate.assert_not_called()

    def test_health_and_inference_are_confined_to_private_loopback(self):
        command = worker.model_command("llama-server", "model.gguf")
        self.assertEqual(command[command.index("--host") + 1], "127.0.0.1")
        self.assertEqual(command[command.index("--port") + 1], "8080")
        self.assertIn("--offline", command)
        self.assertEqual(command[command.index("--cache-ram") + 1], "0")
        self.assertEqual(worker.LOCAL, "http://127.0.0.1:8080")
        unit = (Path(__file__).parent / "xpanel-hermes.service").read_text().splitlines()
        for setting in ("PrivateNetwork=yes", "RestrictAddressFamilies=AF_UNIX AF_INET",
                        "MemoryMax=3G", "CPUQuota=150%"):
            self.assertIn(setting, unit)
        with patch.object(worker, "HTTPConnection") as connector:
            response = connector.return_value.getresponse.return_value
            response.status = 200
            response.read.return_value = b'{"status":"ok"}'
            self.assertTrue(worker.healthy())
            connector.assert_called_once_with("127.0.0.1", 8080, timeout=0.5)
            connector.return_value.request.assert_called_once_with("GET", "/health")
            response.status = 302
            self.assertFalse(worker.healthy())

    @unittest.skipUnless(os.environ.get("XPANEL_TEST_GGUF"), "local model not supplied")
    def test_local_hermes_turn(self):
        model = Path(os.environ["XPANEL_TEST_GGUF"])
        binary = Path(os.environ["XPANEL_TEST_LLAMA"])
        self.assertTrue(model.is_absolute() and model.is_file())
        self.assertTrue(binary.is_absolute() and binary.is_file())
        with subprocess.Popen(worker.model_command(binary, model),
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as child:
            try:
                worker.wait_ready(child)
                worker.create_agent().close()
                start = time.monotonic()
                client, server = socket.socketpair()
                with client, server:
                    choices = REPORT["actions"] + [f"restart:test-{i}.service" for i in range(94)]
                    report = {**REPORT, "actions": choices, "effects": REPORT["effects"] + ["review"] * 94}
                    client.sendall(json.dumps(report).encode() + b"\n")
                    client.shutdown(socket.SHUT_WR)
                    worker.handle(server, os.getuid())
                    server.shutdown(socket.SHUT_WR)
                    with client.makefile("rb") as reader:
                        reply = json.loads(reader.readline(8192))
                    print("inference_ms", round((time.monotonic() - start) * 1000))
                    print("selected", reply["choice"])
                    self.assertTrue(any("\u0600" <= c <= "\u06ff" for c in reply["text"]))
                    self.assertIn(reply["choice"], [None, *range(len(choices))])
                    self.assertLess(time.monotonic() - start, worker.WATCHDOG_SECONDS)
            finally:
                child.terminate()


if __name__ == "__main__":
    unittest.main()
