from __future__ import annotations

import json
import os
import pickle
import threading
from pathlib import Path

import pytest
from fake_service import HOLD, STATUS, FakeService, error, frame, job

from frameport import Client, FrameportError, _connection, _layout, _transport

SUBMITTED = frame(
    "result",
    {
        "batch_id": None,
        "jobs": [job(worker={"peer": "peer_ab"})],
        "existing": False,
        "warnings": [],
        "cursor": "evt_7",
        "added_later": True,
    },
)


def test_context_manager_checks_the_service(service: FakeService) -> None:
    service.script(STATUS)
    with Client() as client:
        assert service.requests == [{"api_version": 1, "id": 1, "method": "status"}]
    with pytest.raises(FrameportError, match="closed") as caught:
        client.status()
    assert caught.value.code == "INVALID_STATE"


def test_responses_can_arrive_in_pieces(service: FakeService, client: Client) -> None:
    first = threading.Event()
    threading.Timer(0.05, first.set).start()
    service.script(b"\n  \n" + STATUS[:20], first, STATUS[20:])
    assert client.status().state == "ready"


def test_large_responses_are_read_whole(service: FakeService, client: Client) -> None:
    text = "line\n" * 400_000
    service.script(frame("result", [{"attempt": 1, "text": text, "truncated": False}]))
    [log] = client.logs("job_1", attempt=1)
    assert log.text == text
    assert service.params(0) == {"job_id": "job_1", "attempt": 1}


def test_frame_limit_applies_both_ways(
    service: FakeService, client: Client, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(_connection, "MAX_FRAME_BYTES", 200)
    for response in (b"x" * 201, b"x" * 201 + b"\n"):
        service.script(response, HOLD)
        with pytest.raises(FrameportError) as caught:
            client.status()
        assert caught.value.code == "PROTOCOL_MISMATCH"
    with pytest.raises(FrameportError) as caught:
        client.job("j" * 200)
    assert caught.value.code == "LIMIT_EXCEEDED"


def test_submit_sends_absolute_paths_and_the_callers_spelling(
    service: FakeService, client: Client, tmp_path: Path, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.chdir(tmp_path)
    here = Path.cwd()
    (here / "shots").mkdir()
    manifest = {"schema_version": 1, "external_id": "caf\u00e9"}
    (here / "shots/shot.json").write_text(json.dumps(manifest), encoding="utf-8")
    service.script(SUBMITTED)
    service.script(SUBMITTED)

    submitted = client.submit("shots/shot.json", output_dir="./renders", worker="desktop")
    assert submitted.jobs[0].worker == "peer_ab"
    assert submitted.cursor == "evt_7"
    client.submit_batch(manifest, output_dir=here / "out")

    expected = {
        "manifest": manifest,
        "base_dir": str(here / "shots"),
        "worker": "desktop",
        "output_dir": str(here / "renders"),
        "output_label": "./renders",
        "project": None,
    }
    assert service.requests[0]["method"] == "submit"
    assert service.params(0) == expected
    assert service.requests[1]["method"] == "submit_batch"
    assert service.params(1)["base_dir"] == str(here)


def test_job_methods_use_the_documented_requests(service: FakeService, client: Client) -> None:
    one = frame("result", job(error=json.loads(error("RENDER_FAILED"))["data"], state="failed"))
    many = frame("result", [job(), job("job_2")])
    for response in (one, one, one, many, many):
        service.script(response)
    service.script(frame("result", {"video": "/x/a.mp4", "report": "/x/a.json"}))

    failed = client.job("job_1")
    assert failed.is_finished
    assert failed.error is not None
    assert failed.error.code == "RENDER_FAILED"
    assert failed.progress.render_fps == 30.0
    client.cancel("job_1")
    client.retry("job_1")
    assert [j.id for j in client.jobs(states=["queued"], limit=2)] == ["job_1", "job_2"]
    client.retry_failed("batch_1")
    assert client.fetch("job_1", "copy").log is None

    methods = [r["method"] for r in service.requests]
    assert methods == [
        "jobs.get",
        "jobs.cancel",
        "jobs.retry",
        "jobs.list",
        "batches.retry_failed",
        "jobs.fetch",
    ]
    assert service.params(3)["states"] == ["queued"]
    assert service.params(5) == {"job_id": "job_1", "output": os.path.abspath("copy")}


def test_service_errors_keep_their_fields(service: FakeService, client: Client) -> None:
    service.script(error("NOT_FOUND"))
    with pytest.raises(FrameportError, match="Scripted") as caught:
        client.job("job_9")
    assert (caught.value.code, caught.value.stage, caught.value.retryable) == (
        "NOT_FOUND",
        "stream",
        False,
    )
    assert pickle.loads(pickle.dumps(caught.value)).info == caught.value.info


@pytest.mark.parametrize(
    "response",
    [
        b"not json\n",
        b"[]\n",
        frame("result", {"id": "job_1"}),
        frame("result", job(attempt=True)),
        frame("heartbeat"),
        frame("result", job(), request_id=2),
        error("PROTOCOL_MISMATCH", request_id=0),
    ],
)
def test_unreadable_responses(service: FakeService, client: Client, response: bytes) -> None:
    service.script(response)
    with pytest.raises(FrameportError) as caught:
        client.job("job_1")
    assert caught.value.code == "PROTOCOL_MISMATCH"


def test_a_broken_connection_is_not_retried(service: FakeService, client: Client) -> None:
    service.script(STATUS[:30])
    with pytest.raises(FrameportError, match="may still have completed") as caught:
        client.status()
    assert caught.value.code == "SERVICE_UNAVAILABLE"
    assert caught.value.retryable
    assert len(service.requests) == 1
    # The client itself is still usable.
    service.script(STATUS)
    client.status()


def test_call_timeout(service: FakeService) -> None:
    service.script(HOLD)
    with pytest.raises(FrameportError) as caught:
        Client(timeout=0.05).status()
    assert caught.value.code == "TIMEOUT"


def test_a_stopped_service(service: FakeService, client: Client) -> None:
    service.stop()
    with pytest.raises(FrameportError, match="not running") as caught:
        client.status()
    assert caught.value.code == "SERVICE_UNAVAILABLE"


def test_another_users_socket_is_refused(
    service: FakeService, client: Client, monkeypatch: pytest.MonkeyPatch
) -> None:
    monkeypatch.setattr(_transport, "_peer_user", lambda _: os.geteuid() + 1)
    with pytest.raises(FrameportError) as caught:
        client.status()
    assert caught.value.code == "PERMISSION_DENIED"
    assert service.requests == []


def test_a_long_home_works(tmp_path: Path) -> None:
    home = tmp_path / ("x" * 100)
    home.mkdir()
    service = FakeService(home)
    try:
        assert len(_layout.endpoint(str(home))) < 104
        service.script(STATUS)
        assert Client(home).status().api_version == 1
    finally:
        service.stop()
