from __future__ import annotations

import threading
import time

import pytest
from fake_service import HOLD, FakeService, completed, error, event, frame, job, snapshot

from frameport import (
    BatchFinished,
    Client,
    Event,
    FrameportError,
    JobCompleted,
    JobProgress,
    JobStateChanged,
    Snapshot,
    UnknownEvent,
    _client,
)

END = frame("end")


def cursors(items: list[Snapshot | Event]) -> list[str]:
    return [("snapshot " if isinstance(i, Snapshot) else "") + i.cursor for i in items]


def test_yields_typed_events_until_the_end(service: FakeService, client: Client) -> None:
    progress = event(2, "job.progress", state="rendering", progress={"frames_done": 3})
    service.script(
        snapshot(1),
        event(2),
        frame("heartbeat"),
        progress,
        event(3, "job.new", x=1),
        completed(4),
        END,
    )
    start, state, frames, unknown, done = client.watch("job_1", progress=True)
    assert isinstance(start, Snapshot)
    assert start.jobs[0].state == "queued"
    assert isinstance(state, JobStateChanged)
    assert state.state == "rendering"
    assert isinstance(frames, JobProgress)
    assert frames.progress.frames_done == 3
    assert isinstance(unknown, UnknownEvent)
    assert (unknown.type, unknown.data["x"]) == ("job.new", 1)
    assert isinstance(done, JobCompleted)
    assert done.artifacts.video == "renders/job_1.mp4"
    assert service.requests == [
        {
            "api_version": 1,
            "id": 1,
            "method": "watch",
            "params": {
                "job_id": "job_1",
                "batch_id": None,
                "after": None,
                "terminal_only": False,
                "progress": True,
            },
        }
    ]


def test_events_arrive_without_waiting_for_more(service: FakeService, client: Client) -> None:
    service.script(snapshot(1), event(2), HOLD)
    watch = client.watch("job_1", timeout=5)
    assert isinstance(next(watch), Snapshot)
    assert next(watch).cursor == "evt_2"
    watch.close()


def test_resumes_after_the_last_event_and_drops_repeats(
    service: FakeService, client: Client
) -> None:
    # The second connection dies in the middle of a line.
    service.script(snapshot(1), event(2), event(3))
    service.script(snapshot(3), event(3), event(4), completed(5)[:40])
    service.script(error("STREAM_ERROR", retryable=True))
    service.script(snapshot(5), completed(5), END)
    items = list(client.watch("job_1"))
    assert cursors(items) == ["snapshot evt_1", "evt_2", "evt_3", "evt_4", "evt_5"]
    assert [service.params(i)["after"] for i in range(4)] == [None, "evt_3", "evt_4", "evt_4"]


def test_progress_is_never_a_resume_point(service: FakeService, client: Client) -> None:
    service.script(snapshot(1), event(2), event(9, "job.progress", state="rendering", progress={}))
    service.script(snapshot(9), completed(9), END)
    assert cursors(list(client.watch("job_1")))[-1] == "evt_9"
    assert service.params(1)["after"] == "evt_2"


def test_without_a_resume_point_a_new_snapshot_follows(
    service: FakeService, client: Client
) -> None:
    # Results from before the snapshot have older cursors than the snapshot.
    service.script(snapshot(9), completed(4))
    service.script(snapshot(9), completed(4), completed(6, "job_2"), event(10), END)
    items = list(client.watch(batch_id="batch_1"))
    assert cursors(items) == ["snapshot evt_9", "evt_4", "snapshot evt_9", "evt_6", "evt_10"]
    assert service.params(1)["after"] is None


def test_an_event_is_not_passed_until_the_consumer_returns(
    service: FakeService, client: Client
) -> None:
    service.script(snapshot(1), event(2), event(3))
    watch = client.watch("job_1")
    assert cursors([next(watch), next(watch)])[-1] == "evt_2"
    watch.close()
    # The consumer saved nothing after evt_1, so evt_2 comes again.
    service.script(snapshot(3), event(2), event(3), END)
    assert cursors(list(client.watch("job_1", after="evt_1"))) == [
        "snapshot evt_3",
        "evt_2",
        "evt_3",
    ]
    assert service.params(1)["after"] == "evt_1"


def test_an_expired_cursor_is_reported(service: FakeService, client: Client) -> None:
    service.script(error("CURSOR_EXPIRED"))
    with pytest.raises(FrameportError) as caught:
        list(client.watch("job_1", after="evt_1"))
    assert caught.value.code == "CURSOR_EXPIRED"

    # Also when it expires during an outage.
    service.script(snapshot(1), event(2))
    service.script(error("CURSOR_EXPIRED"))
    with pytest.raises(FrameportError) as caught:
        list(client.watch("job_1"))
    assert caught.value.code == "CURSOR_EXPIRED"
    assert len(service.requests) == 3


def test_a_restarted_service_is_found_again(service: FakeService, client: Client) -> None:
    service.script(snapshot(1), event(2), HOLD)
    watch = client.watch("job_1", timeout=10)
    assert cursors([next(watch), next(watch)])[-1] == "evt_2"
    service.stop()
    service.script(snapshot(3), completed(3), END)
    threading.Timer(0.1, service.start).start()
    assert cursors(list(watch)) == ["evt_3"]


def test_gives_up_with_the_resume_point(service: FakeService, client: Client) -> None:
    service.script(snapshot(1), event(2), HOLD)
    watch = client.watch("job_1", reconnect_for=0.1)
    next(watch), next(watch)
    service.stop()
    with pytest.raises(FrameportError) as caught:
        next(watch)
    assert caught.value.code == "STREAM_ERROR"
    assert caught.value.retryable
    assert caught.value.info.details == {"cursor": "evt_2"}


def test_a_service_that_is_not_running_fails_at_once(service: FakeService, client: Client) -> None:
    service.stop()
    with pytest.raises(FrameportError) as caught:
        next(client.watch("job_1"))
    assert caught.value.code == "SERVICE_UNAVAILABLE"


def test_a_silent_connection_is_replaced(
    service: FakeService, client: Client, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(_client, "_SILENCE_LIMIT", 0.1)
    service.script(snapshot(1), event(2), HOLD)
    service.script(snapshot(3), completed(3), END)
    assert cursors(list(client.watch("job_1"))) == ["snapshot evt_1", "evt_2", "evt_3"]


def test_timeout_covers_reading_and_reconnecting(service: FakeService, client: Client) -> None:
    service.script(snapshot(1), HOLD)
    with pytest.raises(FrameportError) as caught:
        list(client.watch("job_1", timeout=0.1))
    assert caught.value.code == "TIMEOUT"

    service.script(snapshot(1), HOLD)
    watch = client.watch("job_1", timeout=0.2)
    next(watch)
    service.stop()
    with pytest.raises(FrameportError) as caught:
        next(watch)
    assert caught.value.code == "TIMEOUT"


def test_close_ends_a_watch_in_another_thread(service: FakeService, client: Client) -> None:
    service.script(snapshot(1), HOLD)
    started, caught = threading.Event(), []

    def consume() -> None:
        try:
            for _ in client.watch("job_1"):
                started.set()
        except FrameportError as e:
            caught.append(e.code)

    thread = threading.Thread(target=consume)
    thread.start()
    assert started.wait(5)
    before = time.monotonic()
    client.close()
    thread.join(5)
    assert caught == ["INVALID_STATE"]
    assert time.monotonic() - before < 2


def test_a_bad_cursor_is_refused_before_connecting(service: FakeService, client: Client) -> None:
    for cursor in ("391", "evt_", "evt_x"):
        with pytest.raises(FrameportError) as caught:
            client.watch("job_1", after=cursor)
        assert caught.value.code == "INVALID_INPUT"
    assert service.requests == []


def test_wait_returns_the_job_whatever_its_outcome(service: FakeService, client: Client) -> None:
    service.script(snapshot(1), completed(2), END)
    # Retried by someone else in the meantime.
    service.script(frame("result", job(attempt=2)))
    service.script(snapshot(3), END)
    service.script(frame("result", job(state="cancelled", attempt=2)))
    result = client.wait("job_1", timeout=5)
    assert (result.state, result.attempt) == ("cancelled", 2)
    assert service.params(0)["terminal_only"]


def test_wait_batch_returns_the_newest_summary(service: FakeService, client: Client) -> None:
    def finished(cursor: int, *done: str) -> bytes:
        summary = {"total": 2, "completed": list(done), "failed": [], "cancelled": []}
        return event(cursor, "batch.finished", batch_id="batch_1", summary=summary)

    service.script(snapshot(1), finished(2, "job_1"), finished(3, "job_1", "job_2"), END)
    assert client.wait_batch("batch_1").completed == ["job_1", "job_2"]

    service.script(snapshot(5), finished(3, "job_1"), END)
    [_, event_] = client.watch(batch_id="batch_1")
    assert isinstance(event_, BatchFinished)
