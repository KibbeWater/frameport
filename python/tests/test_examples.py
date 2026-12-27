"""Runs the examples as a user would."""

from __future__ import annotations

import importlib.util
import json
import subprocess
import sys
from collections.abc import Iterator
from pathlib import Path
from typing import Any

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


@pytest.fixture
def tool() -> Iterator[Any]:
    spec = importlib.util.spec_from_file_location("staged_shot", EXAMPLES / "staged_shot.py")
    assert spec and spec.loader
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    yield module


PNG = b"\x89PNG\r\n\x1a\n"


def test_a_staged_shot_needs_nothing_from_this_computer(tool: Any, tmp_path: Path) -> None:
    work = tmp_path / "wörk dir"
    for skin in ("a/face.png", "b/face.png"):
        (work / skin).parent.mkdir(parents=True)
        (work / skin).write_bytes(PNG + skin.encode())
    row = "slim\t0.5\t-3\t64\t0,1,2;40,3,4\that, \r\n"
    cast = work / "cast.tsv"
    lines = [f"{work}/a/face.png\t{row}", f"{work}/b/face.png\twide\t1\n", f"a/face.png\t{row}"]
    cast.write_bytes("".join(lines).encode())
    (work / "editor.json").write_text("{}")
    (work / "shot.mp4.set").write_text("0 64 0 stone\n")
    root = tmp_path / "staged"

    def stage(name: str, **more: Any) -> Any:
        return tool.stage(
            root,
            name,
            profile="vertical",
            provider="com.example.staging",
            replay=work / "town.zip",
            editor_state=work / "editor.json",
            ticks=(40, 80),
            **more,
        )

    manifest = stage(
        "shot-001",
        cast=cast,
        blocks=work / "shot.mp4.set",
        actors=work / "missing.actors",
        retain=work / "shot.mp4.retain",
        options={"actor_speed": 0.85},
        settings={"fps": 15},
    )
    scene = manifest["extensions"]["dev.frameport.scene"]
    assert scene["required"] is True
    assert scene["data"]["options"] == {"actor_speed": 0.85, "retain_replay_cast": False}
    assert scene["assets"] == {
        "cast": "shot-001/scene/cast.tsv",
        "skin_0": "shot-001/scene/skin_0.png",
        "skin_1": "shot-001/scene/skin_1.png",
        "set": "shot-001/scene/set",
    }
    copied = (root / scene["assets"]["cast"]).read_bytes()
    assert copied == f"skin_0\t{row}skin_1\twide\t1\nskin_0\t{row}".encode()
    assert (root / scene["assets"]["skin_1"]).read_bytes().endswith(b"b/face.png")
    assert (manifest["settings"]["fps"], manifest["settings"]["end_tick"]) == (15, 80)
    assert json.loads((root / "shot-001.json").read_text(encoding="utf-8")) == manifest

    # The next shot changes the shared file. This one keeps what it had.
    cast.write_text(f"{work}/b/face.png\twide\t9\n")
    other = stage("shot-002", cast=cast)
    assert (root / scene["assets"]["cast"]).read_bytes() == copied
    assert set(other["extensions"]["dev.frameport.scene"]["assets"]) == {"cast", "skin_0"}

    # Staging again replaces a shot, but never a directory with other files.
    stage("shot-002")
    assert not (root / "shot-002/scene/cast.tsv").exists()
    (root / "mine").mkdir()
    (root / "mine/cast.tsv").write_text("precious")
    for name in ("mine", "../wörk dir", str(work), ".."):
        with pytest.raises(ValueError):
            stage(name)
    with pytest.raises(FileNotFoundError):
        stage("shot-001", cast=work / "missing.tsv")
    assert (root / "mine/cast.tsv").exists() and cast.exists()
    assert (root / scene["assets"]["cast"]).read_bytes() == copied
    assert not list(root.glob(".staging-*"))


def test_a_broken_cast_is_explained(tool: Any, tmp_path: Path) -> None:
    (tmp_path / "scene").mkdir()
    (tmp_path / "note.txt").write_text("no picture")
    for text, reason in [
        ("only one column\n", "line 1 of the cast has no columns"),
        ("\nnote.txt\twide\n", "the skin in line 2 of the cast is not a PNG"),
    ]:
        (tmp_path / "cast.tsv").write_text(text)
        with pytest.raises(ValueError, match=reason):
            tool.snapshot_cast(tmp_path / "cast.tsv", tmp_path / "scene")


def test_staged_shot(service: FakeService, tmp_path: Path) -> None:
    for name in ("editor.json", "town.zip"):
        (tmp_path / name).write_text("{}")
    files = ["renders/a.files/camera.json"]
    artifacts = {"video": "renders/a.mp4", "report": "renders/a.json", "files": files}
    service.script(STATUS)
    service.script(frame("result", {"valid": True, "errors": [], "warnings": [], "unverified": []}))
    service.script(submitted())
    service.script(snapshot(1), completed(2), frame("end"))
    service.script(frame("result", job(state="completed", artifacts=artifacts)))
    result = run(
        "staged_shot.py",
        *("shot-001", "--profile", "vertical", "--provider", "com.example.staging"),
        *("--replay", tmp_path / "town.zip", "--editor-state", tmp_path / "editor.json"),
        *("--ticks", 40, 80, "--option", "crowd=true", "--stage", tmp_path / "staged"),
    )
    expected = "renders/a.mp4\nrenders/a.json\nrenders/a.files/camera.json\n"
    assert (result.returncode, result.stdout, result.stderr) == (0, expected, "")
    submission = service.params(2)
    assert submission["base_dir"] == str(tmp_path / "staged")
    data = submission["manifest"]["extensions"]["dev.frameport.scene"]["data"]
    assert data["options"] == {"crowd": True}
