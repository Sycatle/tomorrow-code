"""Client of the HTTP API of tmrw (`/api/v1`), the Python twin of `sdk/ts`.

Standard library only. `create_tmrw()` starts the daemon unless one answers, as `createTmrw()`
does; `TmrwClient` holds the same groups of calls as the TypeScript client.
"""

from __future__ import annotations

import json
import os
import subprocess
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from typing import Any, Callable, Iterator, Optional

DEFAULT_PORT = 7420

__all__ = ["DEFAULT_PORT", "Tmrw", "TmrwClient", "TmrwError", "TmrwEvent", "create_tmrw"]


class TmrwError(Exception):
    """An answer of the API that is not a success."""

    def __init__(self, status: int, path: str) -> None:
        super().__init__(f"tmrw {path}: HTTP {status}")
        self.status = status
        self.path = path


@dataclass
class TmrwEvent:
    """One event of a stream: its id, to resume from (`since`), and its data."""

    id: str
    data: Any


class _Group:
    def __init__(self, **calls: Callable[..., Any]) -> None:
        self.__dict__.update(calls)


class TmrwClient:
    """The calls of `/api/v1`, grouped as the TypeScript client groups them."""

    def __init__(self, base_url: str, token: Optional[str] = None, timeout: float = 600.0) -> None:
        self.base = base_url.rstrip("/")
        self.token = token if token is not None else os.environ.get("TMRW_TOKEN")
        self.timeout = timeout
        s = self._session_path
        self.session = _Group(
            list=lambda: self.get("/sessions"),
            create=lambda **body: self.post("/sessions", body),
            get=lambda id: self.get(s(id)),
            delete=lambda id: self.call("DELETE", s(id)),
            messages=lambda id: self.get(f"{s(id)}/messages"),
            prompt=lambda id, text: self.post(f"{s(id)}/prompt", {"text": text}),
            prompt_async=lambda id, text: self.post(f"{s(id)}/prompt_async", {"text": text}),
            abort=lambda id: self.post(f"{s(id)}/abort"),
            fork=lambda id, task: self.post(f"{s(id)}/fork", {"task": task}),
            children=lambda id: self.get(f"{s(id)}/children"),
            diff=lambda id: self.get(f"{s(id)}/diff"),
            todo=lambda id: self.get(f"{s(id)}/todo"),
            revert=lambda id, **body: self.post(f"{s(id)}/revert", body),
            unrevert=lambda id: self.post(f"{s(id)}/unrevert"),
            summarize=lambda id, **body: self.post(f"{s(id)}/summarize", body),
            command=lambda id, **body: self.post(f"{s(id)}/command", body),
            shell=lambda id, **body: self.post(f"{s(id)}/shell", body),
            model=lambda id, **body: self.post(f"{s(id)}/model", body),
            effort=lambda id, **body: self.post(f"{s(id)}/effort", body),
            mode=lambda id, **body: self.post(f"{s(id)}/mode", body),
            permissions=lambda id: self.get(f"{s(id)}/permissions"),
            reply=lambda id, request, answer: self.post(
                f"{s(id)}/permissions/{_enc(request)}/reply", answer
            ),
            reject=lambda id, request, **body: self.post(
                f"{s(id)}/permissions/{_enc(request)}/reject", body
            ),
        )
        self.event = _Group(
            subscribe=lambda since=None: self.subscribe("/events", since),
            session=lambda id, since=None: self.subscribe(f"{s(id)}/events", since),
        )
        self.config = _Group(
            get=lambda: self.get("/config"),
            set=lambda key, value: self.call("PUT", f"/config/{_enc(key)}", value),
            reset=lambda key: self.call("DELETE", f"/config/{_enc(key)}"),
        )
        self.provider = _Group(list=lambda: self.get("/provider"), account=lambda: self.get("/account"))
        self.model = _Group(list=lambda: self.get("/model"))
        self.agent = _Group(list=lambda: self.get("/agent"))
        self.command = _Group(list=lambda: self.get("/command"))
        self.skill = _Group(list=lambda: self.get("/skill"))
        self.mcp = _Group(
            list=lambda: self.get("/mcp"),
            connect=lambda name: self.post(f"/mcp/{_enc(name)}/connect"),
            disconnect=lambda name: self.post(f"/mcp/{_enc(name)}/disconnect"),
        )
        self.find = _Group(
            text=lambda pattern: self.get("/find" + _query(pattern=pattern)),
            files=lambda query: self.get("/find/file" + _query(query=query)),
        )
        self.file = _Group(read=lambda path: self.get("/file" + _query(path=path)))
        self.vcs = _Group(status=lambda: self.get("/vcs"), diff=lambda: self.get("/vcs/diff"))

    @staticmethod
    def _session_path(id: str) -> str:
        return f"/sessions/{_enc(id)}"

    def health(self) -> Any:
        return self.get("/health")

    def _request(self, method: str, path: str, body: Any = None, accept: Optional[str] = None):
        headers = {}
        if self.token:
            headers["authorization"] = f"Bearer {self.token}"
        data = None
        if body is not None:
            headers["content-type"] = "application/json"
            data = json.dumps(body).encode()
        if accept:
            headers["accept"] = accept
        request = urllib.request.Request(
            f"{self.base}/api/v1{path}", data=data, method=method, headers=headers
        )
        try:
            return urllib.request.urlopen(request, timeout=self.timeout)
        except urllib.error.HTTPError as error:
            raise TmrwError(error.code, path) from None

    def call(self, method: str, path: str, body: Any = None) -> Any:
        with self._request(method, path, body) as response:
            text = response.read().decode()
        return json.loads(text) if text else None

    def get(self, path: str) -> Any:
        return self.call("GET", path)

    def post(self, path: str, body: Any = None) -> Any:
        return self.call("POST", path, {} if body is None else body)

    def subscribe(self, path: str, since: Optional[int] = None) -> Iterator[TmrwEvent]:
        """The events of a server-sent stream, resuming after `since`."""
        response = self._request("GET", path + _query(since=since), accept="text/event-stream")
        with response:
            id, data = "", []
            for raw in response:
                line = raw.decode().rstrip("\r\n")
                if line == "":
                    if data:
                        yield TmrwEvent(id=id, data=json.loads("\n".join(data)))
                    id, data = "", []
                elif line.startswith("id:"):
                    id = line[3:].strip()
                elif line.startswith("data:"):
                    data.append(line[5:].lstrip())


@dataclass
class Tmrw:
    client: TmrwClient
    url: str
    _child: Optional[subprocess.Popen] = None

    def close(self) -> None:
        if self._child is not None:
            self._child.kill()
            self._child = None


def create_tmrw(port: int = DEFAULT_PORT, token: Optional[str] = None, bin: str = "tmrw") -> Tmrw:
    """Starts the daemon (`tmrw daemon run`) unless one already answers on `port`."""
    url = f"http://127.0.0.1:{port}"
    client = TmrwClient(url, token=token)

    def alive() -> bool:
        try:
            client.health()
            return True
        except (TmrwError, OSError):
            return False

    child = None
    if not alive():
        child = subprocess.Popen(
            [bin, "daemon", "run"], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        for _ in range(100):
            if alive():
                break
            time.sleep(0.1)
        else:
            child.kill()
            raise RuntimeError(f"tmrw daemon did not answer on {url}")
    return Tmrw(client=client, url=url, _child=child)


def _enc(text: str) -> str:
    return urllib.parse.quote(text, safe="")


def _query(**params: Any) -> str:
    kept = {key: str(value) for key, value in params.items() if value is not None}
    return "?" + urllib.parse.urlencode(kept) if kept else ""
