"""JSON lines over one stream. Must match ``crates/ipc/src/frame.rs``."""

from __future__ import annotations

import json
import time
from typing import Any

from ._transport import Stream
from ._types import ErrorInfo, FrameportError, decode, unreadable

API_VERSION = 1
MAX_FRAME_BYTES = 16 * 1024 * 1024
"""Longest line either side accepts, without its newline."""

# Each connection carries a single request.
_REQUEST_ID = 1


class Deadline:
    def __init__(self, seconds: float | None) -> None:
        self._at = None if seconds is None else time.monotonic() + seconds

    def remaining(self) -> float | None:
        return None if self._at is None else max(0.0, self._at - time.monotonic())


def timed_out() -> FrameportError:
    return FrameportError.new(
        "TIMEOUT",
        "stream",
        "The time limit was reached. Nothing was cancelled, so a request may still complete "
        "and renders keep running.",
        retryable=True,
    )


def _unavailable(message: str) -> FrameportError:
    return FrameportError.new("SERVICE_UNAVAILABLE", "request", message, retryable=True)


def _lost() -> FrameportError:
    return _unavailable(
        "The connection to the Frameport service was lost. The request may still have completed."
    )


class Connection:
    def __init__(self, endpoint: str) -> None:
        self._received = bytearray()
        self._searched = 0
        try:
            self._stream = Stream(endpoint)
        except PermissionError:
            raise FrameportError.new(
                "PERMISSION_DENIED",
                "request",
                "The local endpoint belongs to another user. Check FRAMEPORT_HOME.",
            ) from None
        except OSError:
            raise _unavailable(
                "The Frameport service is not running. Start Frameport and try again."
            ) from None

    def send(self, method: str, params: object) -> None:
        frame = {"api_version": API_VERSION, "id": _REQUEST_ID, "method": method}
        if params is not None:
            frame["params"] = params
        line = json.dumps(frame, allow_nan=False, separators=(",", ":")).encode()
        if len(line) > MAX_FRAME_BYTES:
            raise FrameportError.new(
                "LIMIT_EXCEEDED",
                "request",
                f"A message is larger than {MAX_FRAME_BYTES >> 20} MiB. Send less at once.",
            )
        try:
            self._stream.write(line + b"\n")
        except OSError:
            raise _lost() from None

    def receive(self, deadline: Deadline, silence_limit: float | None = None) -> tuple[str, Any]:
        """The next response as ``(kind, data)``. An error response is raised."""
        try:
            frame = json.loads(self._read_line(deadline, silence_limit))
            request_id, kind, data = frame["id"], frame["kind"], frame.get("data")
        except (ValueError, TypeError, KeyError, RecursionError):
            raise unreadable() from None
        # Errors about the connection itself have the id zero.
        if kind == "error" and request_id in (0, _REQUEST_ID):
            raise FrameportError(decode(ErrorInfo, data))
        if request_id != _REQUEST_ID:
            raise unreadable()
        return kind, data

    def _read_line(self, deadline: Deadline, silence_limit: float | None) -> bytes:
        silence = Deadline(silence_limit)
        while True:
            end = self._received.find(b"\n", self._searched)
            if max(end, len(self._received) if end < 0 else 0) > MAX_FRAME_BYTES:
                raise unreadable()
            if end >= 0:
                line = bytes(self._received[:end])
                del self._received[: end + 1]
                self._searched = 0
                if line.strip():
                    return line
                continue
            self._searched = len(self._received)
            left, quiet = deadline.remaining(), silence.remaining()
            if left == 0:
                raise timed_out()
            limits = [limit for limit in (left, quiet) if limit is not None]
            try:
                chunk = self._stream.read(min(limits, default=None))
            except TimeoutError:
                if deadline.remaining() == 0:
                    raise timed_out() from None
                if silence.remaining() == 0:
                    raise _unavailable("The Frameport service stopped responding.") from None
                continue
            except OSError:
                raise _lost() from None
            if not chunk:
                # A partial line is worthless, because its writer died.
                raise _lost()
            self._received += chunk

    def abort(self) -> None:
        """Makes a blocked ``receive`` in another thread fail."""
        self._stream.abort()

    def close(self) -> None:
        self._stream.close()
