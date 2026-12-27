"""Runs the examples as a user would."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import pytest
from fake_service import STATUS, FakeService, completed, error, event, frame, job, snapshot

EXAMPLES = Path(__file__).parent.parent / "examples"


@pytest.fixture
def manifest(tmp_path: Path) -> Path:
    path = tmp_path / "shot.json"
    path.write_text(json.dumps({"schema_version": 1}), encoding="utf-8")
    return path


def run(name: str, *args: object) -> subprocess.CompletedProcess[str]:
    command = [sys.executable, str(EXAMPLES / name), *map(str, args)]
    return subprocess.run(command, capture_output=True, text=True, timeout=30, check=False)


def submitted(*, existing: bool = False, batch_id: str | None = None) -> bytes:
    body = {"jobs": [job()], "warnings": [], "cursor": "evt_1", "existing": existing}
    return frame("result", {**body, "batch_id": batch_id})


def test_single_shot(service: FakeService, manifest: Path) -> None:
    artifacts = {"video": "renders/a.mp4", "report": "renders/a.json"}
    service.script(STATUS)
    service.script(frame("result", {"valid": True, "errors": [], "warnings": [], "unverified": []}))
    service.script(submitted())
    service.script(snapshot(1), completed(2), frame("end"))
    service.script(frame("result", job(state="completed", artifacts=artifacts)))
    result = run("single_shot.py", manifest)
    assert (result.returncode, result.stdout) == (0, "renders/a.mp4\nrenders/a.json\n")


def test_batch_continues_from_its_checkpoint(
    service: FakeService, manifest: Path, tmp_path: Path
) -> None:
    checkpoint = tmp_path / "cursor"
    checkpoint.write_text("evt_2", encoding="utf-8")
    summary = {"total": 1, "completed": ["job_1"], "failed": [], "cancelled": []}
    service.script(STATUS)
    service.script(submitted(existing=True, batch_id="batch_1"))
    service.script(error("CURSOR_EXPIRED"))
    service.script(
        snapshot(8),
        completed(7),
        event(8, "batch.finished", batch_id="batch_1", summary=summary),
        frame("end"),
    )
    service.script(frame("result", [job(state="completed")]))
    result = run("batch.py", manifest, "--checkpoint", checkpoint)
    assert result.stdout == "ready: renders/job_1.mp4\n1 of 1 shots completed\n"
    assert result.returncode == 0
    assert [service.params(i)["after"] for i in (2, 3)] == ["evt_2", None]
    assert checkpoint.read_text(encoding="utf-8") == "evt_8"


def test_examples_report_a_missing_service(service: FakeService, manifest: Path) -> None:
    service.stop()
    result = run("single_shot.py", manifest)
    assert result.returncode == 1
    assert "not running" in result.stderr
