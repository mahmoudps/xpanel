import io
import json
import unittest
import urllib.error
from email.message import Message
from unittest import mock

from xpanel_sdk import Client, XpanelApiError


class Answer(io.BytesIO):
    """A successful reply; urllib returns it as a context manager."""

    def __init__(self, body, content_type="application/json"):
        super().__init__(body)
        self.headers = Message()
        self.headers["Content-Type"] = content_type


def refuse(status, body, headers=None):
    message = Message()
    for key, value in (headers or {}).items():
        message[key] = value
    return urllib.error.HTTPError("https://h", status, "refused", message, io.BytesIO(json.dumps(body).encode()))


class ClientTest(unittest.TestCase):
    def client(self, *answers):
        client = Client("server", "https://h.example.test:2087/", "xp_t")
        client._open = mock.Mock(side_effect=answers)
        self.addCleanup(mock.patch.stopall)
        self.sleep = mock.patch("time.sleep").start()
        return client

    def test_a_call_fills_its_path_and_sends_the_token(self):
        client = self.client(Answer(b'{"username": "alice"}'))
        self.assertEqual(client.call("accounts.get", path={"id": "alice"}), {"username": "alice"})
        request = client._open.call_args.args[0]
        self.assertEqual(request.full_url, "https://h.example.test:2087/api/accounts/alice")
        self.assertEqual(request.get_header("Authorization"), "Bearer xp_t")
        with self.assertRaises(TypeError):
            client.call("accounts.get", path={"id": ".."})

    def test_only_a_repeatable_call_is_retried(self):
        busy = {"code": "SERVICE_UNAVAILABLE", "detail": "busy"}
        client = self.client(refuse(503, busy, {"Retry-After": "7"}), Answer(b"{}"))
        client.call("accounts.list")
        self.sleep.assert_called_once_with(7)

        client = self.client(refuse(503, busy))
        with self.assertRaises(XpanelApiError) as caught:
            client.call("accounts.bulk_owner", body={"accounts": ["alice"], "owner": "root"})
        self.assertTrue(caught.exception.unknown_outcome)
        self.assertEqual(client._open.call_count, 1)

        client = self.client(ConnectionResetError(), Answer(b"{}"))
        client.call("accounts.bulk_owner", body={"owner": "root"}, idempotency_key="order-1")
        sent = client._open.call_args.args[0]
        self.assertEqual(sent.get_header("Idempotency-key"), "order-1")

    def test_a_problem_becomes_a_typed_error(self):
        problem = {"code": "VALIDATION", "detail": "bad name", "stateChanged": False, "fields": {"name": "too long"}}
        with self.assertRaises(XpanelApiError) as caught:
            self.client(refuse(400, problem)).call("accounts.bulk_owner")
        error = caught.exception
        self.assertEqual((error.status, error.code, str(error)), (400, "VALIDATION", "bad name"))
        self.assertIs(error.state_changed, False)
        self.assertEqual(error.fields, {"name": "too long"})

    def test_pages_follow_the_cursor(self):
        client = self.client(Answer(b'{"nextCursor": "b"}'), Answer(b'{"nextCursor": null}'))
        self.assertEqual(len(list(client.pages("audit.get", query={"limit": 1}))), 2)
        self.assertIn("cursor=b", client._open.call_args.args[0].full_url)

    def test_the_metrics_come_as_text(self):
        text = "# TYPE xpanel_cpus gauge\nxpanel_cpus 2\n# EOF\n"
        client = self.client(Answer(text.encode(), "application/openmetrics-text; version=1.0.0; charset=utf-8"))
        self.assertEqual(client.call("server.metrics"), text)

    def test_a_token_never_travels_in_the_clear(self):
        with self.assertRaises(ValueError):
            Client("server", "http://h", "xp_t")


if __name__ == "__main__":
    unittest.main()
