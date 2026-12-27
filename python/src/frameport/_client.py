from __future__ import annotations

import contextlib
import json
import os
import threading
import time
from collections.abc import Generator, Iterable, Iterator, Mapping
from pathlib import Path
from types import TracebackType
from typing import Any, TypeAlias

from ._connection import Connection, Deadline, timed_out
from ._layout import endpoint, resolve_home
from ._types import (
    Artifacts,
    AttemptLog,
    BatchFinished,
    BatchSummary,
    Capabilities,
    Event,
    FrameportError,
    Job,
    JobProgress,
    JobState,
    Snapshot,
    Status,
    Submitted,
    ValidationReport,
    decode,
    decode_event,
    unreadable,
)

StrPath: TypeAlias = str | os.PathLike[str]
Manifest: TypeAlias = Mapping[str, object] | StrPath
"""A parsed manifest, or the path of a JSON file."""

# An open watch carries at least a heartbeat every 15 seconds.
_SILENCE_LIMIT = 45.0
_FIRST_DELAY = 0.25
_LONGEST_DELAY = 10.0


class Client:
    """Talks to the Frameport service of the current user.

    Every call uses its own connection, so a client can be shared between
    threads and keeps working after the service restarts. Failures raise
    ``FrameportError``.
    """

    def __init__(self, home: StrPath | None = None, *, timeout: float | None = None) -> None:
        """``home`` overrides ``FRAMEPORT_HOME`` and the platform's data
        directory. ``timeout`` limits each call in seconds. Submitting large
        inputs can take a while, so there is no limit by default."""
        self._home = resolve_home() if home is None else os.path.abspath(home)
        self._timeout = timeout
        self._closed = threading.Event()
        self._lock = threading.Lock()
        self._connections: set[Connection] = set()

    def __enter__(self) -> Client:
        """Fails early if the service is not running or not compatible."""
        self.status()
        return self

    def __exit__(
        self,
        kind: type[BaseException] | None,
        error: BaseException | None,
        traceback: TracebackType | None,
    ) -> None:
        self.close()

    def close(self) -> None:
        """Ends open watches, also those in other threads. Renders keep running."""
        with self._lock:
            self._closed.set()
            for connection in self._connections:
                connection.abort()

    def status(self) -> Status:
        return decode(Status, self.call("status"))

    def capabilities(self) -> Capabilities:
        """Workers, renderers, profiles and supported versions."""
        return decode(Capabilities, self.call("capabilities"))

    def validate(
        self,
        manifest: Manifest,
        *,
        output_dir: StrPath | None = None,
        worker: str | None = None,
        project: str | None = None,
        base_dir: StrPath | None = None,
    ) -> ValidationReport:
        """Checks one shot without submitting it. Problems are in the report."""
        params = _submission(manifest, output_dir, worker, project, base_dir)
        return decode(ValidationReport, self.call("validate", params))

    def submit(
        self,
        manifest: Manifest,
        *,
        output_dir: StrPath,
        worker: str | None = None,
        project: str | None = None,
        base_dir: StrPath | None = None,
    ) -> Submitted:
        """Queues one shot. It is stored durably once this returns.

        Submitting the same content again returns the earlier job, so it is safe
        to repeat a call whose connection was lost.

        ``base_dir`` is where relative input paths start. It defaults to the
        directory of the manifest file, or the current directory when
        ``manifest`` is not a path.
        """
        params = _submission(manifest, output_dir, worker, project, base_dir)
        return decode(Submitted, self.call("submit", params))

    def submit_batch(
        self,
        manifest: Manifest,
        *,
        output_dir: StrPath,
        worker: str | None = None,
        project: str | None = None,
        base_dir: StrPath | None = None,
    ) -> Submitted:
        """Queues shots that share one profile. Otherwise like :meth:`submit`."""
        params = _submission(manifest, output_dir, worker, project, base_dir)
        return decode(Submitted, self.call("submit_batch", params))

    def job(self, job_id: str) -> Job:
        return decode(Job, self.call("jobs.get", {"job_id": job_id}))

    def jobs(
        self,
        *,
        batch_id: str | None = None,
        external_id: str | None = None,
        project: str | None = None,
        states: Iterable[JobState] = (),
        limit: int | None = None,
    ) -> list[Job]:
        """Matching jobs, oldest first. ``limit`` keeps the newest ones."""
        params = {
            "batch_id": batch_id,
            "external_id": external_id,
            "project": project,
            "states": list(states),
            "limit": limit,
        }
        return decode(list[Job], self.call("jobs.list", params))

    def cancel(self, job_id: str) -> Job:
        """Returns before the worker confirms. Wait for the job to be sure."""
        return decode(Job, self.call("jobs.cancel", {"job_id": job_id}))

    def retry(self, job_id: str) -> Job:
        """Starts a new attempt of a failed or cancelled job."""
        return decode(Job, self.call("jobs.retry", {"job_id": job_id}))

    def retry_failed(self, batch_id: str) -> list[Job]:
        """Starts new attempts for the failed and cancelled members of a batch."""
        return decode(list[Job], self.call("batches.retry_failed", {"batch_id": batch_id}))

    def logs(self, job_id: str, *, attempt: int | None = None) -> list[AttemptLog]:
        """Logs of one attempt, or of all of them."""
        params = {"job_id": job_id, "attempt": attempt}
        return decode(list[AttemptLog], self.call("jobs.logs", params))

    def fetch(self, job_id: str, output_dir: StrPath) -> Artifacts:
        """Copies the files of a completed job to another local directory."""
        params = {"job_id": job_id, "output": os.path.abspath(output_dir)}
        return decode(Artifacts, self.call("jobs.fetch", params))

    def call(self, method: str, params: Mapping[str, object] | None = None) -> Any:
        """Calls any method of the local API and returns its parsed JSON."""
        if method == "watch":
            raise FrameportError.new(
                "INVALID_INPUT", "request", "Use Client.watch() to watch jobs."
            )
        with self._connect() as connection:
            connection.send(method, params)
            kind, data = connection.receive(Deadline(self._timeout))
        if kind != "result":
            raise unreadable()
        return data

    def watch(
        self,
        job_id: str | None = None,
        *,
        batch_id: str | None = None,
        after: str | None = None,
        terminal_only: bool = False,
        progress: bool = False,
        timeout: float | None = None,
        reconnect_for: float = 60.0,
    ) -> Generator[Snapshot | Event, None, None]:
        """Yields changes as the service reports them, without polling.

        The first item is a :class:`Snapshot`. The events that follow include
        the results of jobs that had already finished. The generator ends once
        the job or every member of the batch is finished. Without a target it
        covers all jobs and never ends.

        Save ``event.cursor`` after handling an event, except for
        :class:`JobProgress`, and pass it as ``after`` to continue later. An
        event can arrive again if it was handled but not saved.

        A lost connection is resumed after the last event. If there is none yet,
        a new snapshot follows. ``STREAM_ERROR`` is raised if the service stays
        away for ``reconnect_for`` seconds, and ``CURSOR_EXPIRED`` if its journal
        no longer reaches back far enough. Then start again without ``after``.

        ``TIMEOUT`` is raised after ``timeout`` seconds. Stopping early never
        cancels a render.
        """
        if after is not None:
            _position(after)
        request = {
            "job_id": job_id,
            "batch_id": batch_id,
            "after": after,
            "terminal_only": terminal_only,
            "progress": progress,
        }
        return self._follow(request, after, timeout, reconnect_for)

    def wait(
        self, job_id: str, *, timeout: float | None = None, reconnect_for: float = 60.0
    ) -> Job:
        """Blocks until the job is finished and returns it. A failed or
        cancelled job is returned too, with its ``error`` set."""
        deadline = Deadline(timeout)
        while True:
            for _ in self.watch(
                job_id,
                terminal_only=True,
                timeout=deadline.remaining(),
                reconnect_for=reconnect_for,
            ):
                pass
            job = self.job(job_id)
            # Otherwise someone has already retried it.
            if job.is_finished:
                return job

    def wait_batch(
        self, batch_id: str, *, timeout: float | None = None, reconnect_for: float = 60.0
    ) -> BatchSummary:
        """Blocks until every member is finished and returns the outcomes."""
        summary = None
        for event in self.watch(
            batch_id=batch_id, terminal_only=True, timeout=timeout, reconnect_for=reconnect_for
        ):
            if isinstance(event, BatchFinished):
                summary = event.summary
        if summary is None:
            raise unreadable()
        return summary

    def _follow(
        self,
        request: Mapping[str, object],
        last: str | None,
        timeout: float | None,
        reconnect_for: float,
    ) -> Generator[Snapshot | Event, None, None]:
        deadline = Deadline(timeout)
        started = False
        # Until an event newer than the snapshot arrives, the service may still
        # be listing jobs that had already finished, whose cursors are older.
        snapshot_position = 0
        listed: set[str] = set()
        lost_since: float | None = None
        delay = _FIRST_DELAY
        while True:
            opened_at: float | None = None
            try:
                with self._connect() as connection:
                    connection.send("watch", {**request, "after": last})
                    while True:
                        kind, data = connection.receive(deadline, _SILENCE_LIMIT)
                        if kind == "heartbeat":
                            continue
                        if kind == "snapshot" and opened_at is None:
                            opened_at = time.monotonic()
                            if started and last is not None:
                                continue  # Resumed. Nothing was missed.
                            snapshot = decode(Snapshot, data)
                            snapshot_position = _position(snapshot.cursor)
                            started = True
                            yield snapshot
                        elif kind == "event" and opened_at is not None:
                            event = decode_event(data)
                            if not isinstance(event, JobProgress):
                                position = _position(event.cursor)
                                if last is not None:
                                    if position <= _position(last):
                                        continue
                                    last = event.cursor
                                elif position > snapshot_position:
                                    last = event.cursor
                                elif event.cursor in listed:
                                    continue
                                else:
                                    listed.add(event.cursor)
                            lost_since = None
                            yield event
                        elif kind == "end" and opened_at is not None:
                            return
                        else:
                            raise unreadable()
            except FrameportError as error:
                lost = error.code in ("STREAM_ERROR", "SERVICE_UNAVAILABLE") and error.retryable
                if not lost or not started:
                    raise
            now = time.monotonic()
            # A connection that opens and fails at once is still the same outage.
            if opened_at is not None and now - opened_at >= _LONGEST_DELAY:
                lost_since = None
            if lost_since is None:
                lost_since, delay = now, _FIRST_DELAY
            if now + delay - lost_since > reconnect_for:
                raise _gave_up(last)
            remaining = deadline.remaining()
            if remaining is not None and remaining <= delay:
                self._closed.wait(remaining)
                raise timed_out()
            self._closed.wait(delay)
            delay = min(delay * 2, _LONGEST_DELAY)

    @contextlib.contextmanager
    def _connect(self) -> Iterator[Connection]:
        self._check_open()
        connection = Connection(endpoint(self._home))
        with self._lock:
            self._connections.add(connection)
        try:
            # It could have been closed while the connection was opening.
            self._check_open()
            yield connection
        except FrameportError:
            self._check_open()
            raise
        finally:
            with self._lock:
                self._connections.discard(connection)
            connection.close()

    def _check_open(self) -> None:
        if self._closed.is_set():
            raise FrameportError.new("INVALID_STATE", "request", "This client is closed.") from None


def _submission(
    manifest: Manifest,
    output_dir: StrPath | None,
    worker: str | None,
    project: str | None,
    base_dir: StrPath | None,
) -> dict[str, object]:
    if isinstance(manifest, Mapping):
        content: object = manifest
        base = base_dir or "."
    else:
        path = Path(manifest)
        content = json.loads(path.read_text(encoding="utf-8"))
        base = base_dir or path.parent
    return {
        "manifest": content,
        "base_dir": os.path.abspath(base),
        "worker": worker,
        "output_dir": None if output_dir is None else os.path.abspath(output_dir),
        # The service spells artifact paths the way the caller did.
        "output_label": None if output_dir is None else os.fspath(output_dir),
        "project": project,
    }


def _position(cursor: str) -> int:
    number = cursor.removeprefix("evt_")
    if number == cursor or not (number.isascii() and number.isdigit()):
        raise FrameportError.new(
            "INVALID_INPUT", "request", "A cursor looks like evt_123. Use one from an event."
        )
    return int(number)


def _gave_up(cursor: str | None) -> FrameportError:
    return FrameportError.new(
        "STREAM_ERROR",
        "stream",
        "The Frameport service did not come back. The renders are not affected. "
        "Resume the watch later.",
        retryable=True,
        details=None if cursor is None else {"cursor": cursor},
    )
