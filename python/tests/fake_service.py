"""A scripted service on a real Unix socket. Each connection plays one script."""

from __future__ import annotations

import contextlib
import json
import shutil
import socket
import threading
from collections import deque
from pathlib import Path
from typing import Any

from frameport._layout import endpoint

HOLD = object()
"""Keeps the connection open until the client leaves or the service stops."""

AT = "2026-01-01T00:00:00.000Z"


def frame(kind: str, data: Any = None, request_id: int = 1) -> bytes:
    body = {"id": request_id, "kind": kind}
    if data is not None:
        body["data"] = data
    return json.dumps(body).encode() + b"\n"


def error(code: str, *, retryable: bool = False, request_id: int = 1) -> bytes:
    data = {"code": code, "stage": "stream", "message": "Scripted.", "retryable": retryable}
    return frame("error", data, request_id)


def event(cursor: int, kind: str = "job.state", **fields: Any) -> bytes:
    body = {"job_id": "job_1", "attempt": 1}
    if kind == "job.state":
        body["state"] = "rendering"
    head = {"schema_version": 1, "cursor": f"evt_{cursor}", "at": AT, "type": kind}
    return frame("event", {**head, **body, **fields})


def completed(cursor: int, job_id: str = "job_1") -> bytes:
    artifacts = {"video": f"renders/{job_id}.mp4", "report": f"renders/{job_id}.json"}
    return event(cursor, "job.completed", job_id=job_id, artifacts=artifacts)


def job(job_id: str = "job_1", state: str = "queued", **fields: Any) -> dict[str, Any]:
    return {
        "id": job_id,
        "external_id": f"shot-{job_id}",
        "project": "test",
        "batch_index": 0,
        "state": state,
        "attempt": 1,
        "input_digest": "b3:" + "0" * 64,
        "profile_revision": "b3:" + "1" * 64,
        "worker": "local",
        "worker_connected": True,
        "created_at": AT,
        "updated_at": AT,
        "progress": {"bytes_sent": 0, "frames_done": None, "render_fps": 30},
        "cursor": "evt_1",
        **fields,
    }


def snapshot(cursor: int, *jobs: dict[str, Any]) -> bytes:
    return frame("snapshot", {"cursor": f"evt_{cursor}", "jobs": list(jobs or [job()])})


STATUS = frame(
    "result",
    {
        "app_version": "0.1.0",
        "api_version": 1,
        "state": "ready",
        "roles": {"controller": True, "worker": False},
        "queue_paused": False,
        "queued": 0,
        "active": [],
        "hosted": 0,
        "pending_approvals": 0,
        "cursor": "evt_1",
        "problems": [],
    },
)


class FakeService:
    def __init__(self, home: Path) -> None:
        self.home = home
        self.requests: list[dict[str, Any]] = []
        self.path = Path(endpoint(str(home)))
        self._scripts: deque[tuple[object, ...]] = deque()
        self._threads: list[threading.Thread] = []
        self._open: list[socket.socket] = []
        self._listener: socket.socket | None = None
        self.start()

    def script(self, *steps: object) -> None:
        """Queues what the next connection receives after its request."""
        self._scripts.append(steps)

    def params(self, index: int) -> Any:
        return self.requests[index]["params"]

    def start(self) -> None:
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self._listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._listener.bind(str(self.path))
        self._listener.listen()
        self._run(self._accept, self._listener)

    def stop(self) -> None:
        listener, self._listener = self._listener, None
        if listener is None:
            return
        # Wakes `accept`, which closing alone does not do everywhere.
        with contextlib.suppress(OSError), socket.socket(socket.AF_UNIX) as wake:
            wake.connect(str(self.path))
        for connection in self._open:
            with contextlib.suppress(OSError):
                connection.shutdown(socket.SHUT_RDWR)
        for thread in self._threads:
            thread.join(5)
            assert not thread.is_alive()
        listener.close()
        self.path.unlink()
        if not self.path.is_relative_to(self.home.resolve()):
            shutil.rmtree(self.path.parent)

    def _run(self, target: Any, *args: Any) -> None:
        thread = threading.Thread(target=target, args=args, daemon=True)
        self._threads.append(thread)
        thread.start()

    def _accept(self, listener: socket.socket) -> None:
        while True:
            connection, _ = listener.accept()
            if self._listener is not listener:
                connection.close()
                return
            self._open.append(connection)
            self._run(self._serve, connection)

    def _serve(self, connection: socket.socket) -> None:
        with connection, connection.makefile("rb") as lines, contextlib.suppress(OSError):
            line = lines.readline()
            if not line:
                return
            assert line.endswith(b"\n")
            self.requests.append(json.loads(line))
            for step in self._scripts.popleft():
                if step is HOLD:
                    assert lines.read() == b""
                elif isinstance(step, threading.Event):
                    step.wait(5)
                else:
                    assert isinstance(step, bytes)
                    connection.sendall(step)
