"""Contract checks and an opt-in real Hermes turn over a private Unix connection."""

import json
import os
from pathlib import Path
import socket
import subprocess
import time
import unittest

import worker

REPORT = {
    "summary": {"measuredAt": 1800000000, "diskPercent": 95, "memoryPercent": 39,
                "apiResponding": True, "agentListening": True, "backupAt": None},
    "host": {"logicalCpus": 4, "failedServices": 1, "missingMetrics": 17},
    "actions": ["linux-health", "analyze-logs"],
    "language": "ar",
}


class WorkerTests(unittest.TestCase):
    def test_only_bounded_numeric_input_and_fixed_names(self):
        message = json.loads(worker.prompt(REPORT))
        self.assertEqual(message["actions"], {"0": "linux-health", "1": "analyze-logs"})
        for delta in [{"log": "unexpected"}, {"summary": {"raw": "data"}},
                      {"host": {"address": "private"}}, {"actions": ["one;two"]},
                      {"actions": ["linux-health"] * 65}, {"language": "system"}]:
            with self.assertRaises(ValueError):
                worker.prompt({**REPORT, **delta})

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
                    client.sendall(json.dumps(REPORT).encode() + b"\n")
                    client.shutdown(socket.SHUT_WR)
                    worker.handle(server, os.getuid())
                    server.shutdown(socket.SHUT_WR)
                    with client.makefile("rb") as reader:
                        reply = json.loads(reader.readline(8192))
                    print("inference_ms", round((time.monotonic() - start) * 1000))
                    print("selected", reply["choice"])
                    self.assertTrue(any("\u0600" <= c <= "\u06ff" for c in reply["text"]))
                    self.assertIn(reply["choice"], [None, 0, 1])
            finally:
                child.terminate()


if __name__ == "__main__":
    unittest.main()
