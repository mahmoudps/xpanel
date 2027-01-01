"""Client of the xPanel account, xWHM server and xMail mailbox APIs."""

from __future__ import annotations

import http.client
import json
import re
import time
import urllib.error
import urllib.parse
import urllib.request
from collections.abc import Iterator, Mapping
from functools import cache
from importlib.resources import files
from typing import Any

__all__ = ["Client", "XpanelApiError"]

_RETRY_STATUS = {429, 502, 503, 504}


class XpanelApiError(Exception):
    """An RFC 9457 problem the API answered, or a call whose outcome is unknown."""

    def __init__(self, status: int, code: str, message: str, problem: dict[str, Any] | None = None):
        super().__init__(message)
        #: The HTTP status; 0 when no answer came.
        self.status = status
        #: A stable machine code, such as FORBIDDEN or VALIDATION.
        self.code = code
        self.problem = problem or {}

    @property
    def fields(self) -> Any:
        """Field messages of a validation problem."""
        return self.problem.get("fields")

    @property
    def state_changed(self) -> bool | None:
        """False when the server is sure it changed nothing."""
        return self.problem.get("stateChanged")

    @property
    def unknown_outcome(self) -> bool:
        """True when a change may or may not have happened: read the state before trying again."""
        return self.problem.get("unknownOutcome") is True


class _NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *_args: Any, **_kwargs: Any) -> None:
        return None


@cache
def _operations() -> dict[str, dict[str, dict[str, Any]]]:
    return json.loads(files(__package__).joinpath("operations.json").read_text("utf-8"))


def _fill_path(template: str, params: Mapping[str, str | int]) -> str:
    def value(match: re.Match[str]) -> str:
        name = match[1]
        if name not in params:
            raise TypeError(f"the path parameter {name} is missing")
        raw = str(params[name])
        wildcard = template.endswith(f"{{{name}}}") and name in ("rest", "path")
        parts = raw.split("/") if wildcard else [raw]
        if any(p in ("", ".", "..") for p in parts):
            raise TypeError(f"the path parameter {name} must not be empty, . or ..")
        return "/".join(urllib.parse.quote(p, safe="") for p in parts)

    return re.sub(r"\{([^}]+)\}", value, template)


def _query_value(value: Any) -> str:
    return str(value).lower() if isinstance(value, bool) else str(value)


class Client:
    """Calls operations of one surface: ``account``, ``server`` or ``mailbox``.

    ``token`` is an API token; it carries its issuer's role, narrowed by its scopes.
    """

    def __init__(self, surface: str, base_url: str, token: str, *, retries: int = 2, timeout: float = 60):
        if surface not in _operations():
            raise ValueError("surface is account, server or mailbox")
        if urllib.parse.urlsplit(base_url).scheme != "https":
            raise ValueError("base_url must be an https address")
        self.surface = surface
        self._table = _operations()[surface]
        self._base = base_url.rstrip("/")
        self._token = token
        self._retries = retries
        self._timeout = timeout
        self._open = urllib.request.build_opener(_NoRedirect).open

    def operation(self, operation_id: str) -> dict[str, Any]:
        try:
            return self._table[operation_id]
        except KeyError:
            raise TypeError(f"{operation_id} is not an operation of the {self.surface} API") from None

    def call(
        self,
        operation_id: str,
        *,
        path: Mapping[str, str | int] | None = None,
        query: Mapping[str, Any] | None = None,
        body: Mapping[str, Any] | None = None,
        idempotency_key: str | None = None,
    ) -> Any:
        """Calls one operation and returns its JSON body, or the text of `server.metrics`.

        With ``idempotency_key`` a POST or PATCH is safe to repeat, so it is retried like a read.
        """
        op = self.operation(operation_id)
        reads = op["method"] == "GET"
        url = self._base + _fill_path(op["path"], path or {})
        pairs = [(k, _query_value(v)) for k, v in (query or {}).items() if v is not None]
        if pairs:
            url += "?" + urllib.parse.urlencode(pairs)
        headers = {"Authorization": f"Bearer {self._token}", "Accept": "application/json"}
        data = None
        if not reads:
            headers["Content-Type"] = "application/json"
            data = json.dumps(body or {}).encode()
        keyed = idempotency_key is not None and op["method"] in ("POST", "PATCH")
        if keyed:
            headers["Idempotency-Key"] = idempotency_key
        retries = self._retries if op["idempotent"] or keyed else 0
        for attempt in range(retries + 1):
            request = urllib.request.Request(url, data=data, headers=headers, method=op["method"])
            wait = min(0.25 * 2**attempt, 4)
            try:
                with self._open(request, timeout=self._timeout) as response:
                    text = response.read()
                    if response.headers.get_content_type() == "application/openmetrics-text":
                        return text.decode()
                    return json.loads(text) if text else None
            except urllib.error.HTTPError as error:
                try:
                    if attempt < retries and error.code in _RETRY_STATUS:
                        after = error.headers.get("Retry-After", "")
                        wait = min(int(after), 30) if after.isdecimal() else wait
                    else:
                        raise self._problem(error, reads) from None
                finally:
                    error.close()
            except (OSError, http.client.HTTPException, ValueError) as error:
                if attempt == retries:
                    raise XpanelApiError(
                        0,
                        "NETWORK",
                        f"{operation_id}: the response could not be verified",
                        {"unknownOutcome": not reads},
                    ) from error
            time.sleep(wait)
        raise AssertionError("unreachable")

    def pages(
        self,
        operation_id: str,
        *,
        path: Mapping[str, str | int] | None = None,
        query: Mapping[str, Any] | None = None,
    ) -> Iterator[Any]:
        """Pages of a list that answers ``nextCursor``."""
        if self.operation(operation_id)["method"] != "GET":
            raise TypeError(f"{operation_id} is not a list")
        params = dict(query or {})
        while True:
            page = self.call(operation_id, path=path, query=params)
            yield page
            cursor = page.get("nextCursor") if isinstance(page, dict) else None
            if not cursor:
                return
            params["cursor"] = cursor

    @staticmethod
    def _problem(error: urllib.error.HTTPError, reads: bool) -> XpanelApiError:
        try:
            problem = json.loads(error.read())
        except (OSError, http.client.HTTPException, ValueError):
            problem = None
        if not isinstance(problem, dict):
            problem = {}
        unsure = error.code == 408 or error.code >= 500
        if not reads and unsure and problem.get("stateChanged") is not False:
            problem["unknownOutcome"] = True
        return XpanelApiError(
            error.code,
            problem.get("code") or f"HTTP_{error.code}",
            problem.get("detail") or str(error.reason),
            problem,
        )
