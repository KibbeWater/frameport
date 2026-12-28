#!/usr/bin/env python3
"""Renders staged and plain shots in the real game and looks at the pictures.

    python run.py --frameport PROGRAM --game FOLDER --java PROGRAM --replay FILE \\
        --provider JAR --work FOLDER

`install.py` makes the game folder, `:game-test:runClientGameTest` the replay
and `:example-scene:build` the provider. Needs numpy and PyAV. The background
service keeps everything in the work folder.
"""

import argparse
import json
import math
import os
import shutil
import subprocess
import sys
import threading
import time
from pathlib import Path

import av
import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "examples"))
import scene as example

FLOOR = -60
START, LENGTH = 20, 40
DEPTH_RANGE = 32
WIDTH, HEIGHT = 640, 360
RED, MAGENTA = (225, 15, 15), (225, 15, 225)
FAILED: list[str] = []


def check(condition: bool, text: str) -> None:
    print(("ok      " if condition else "FAILED  ") + text, flush=True)
    if not condition:
        FAILED.append(text)


class Windows:
    """Looks for visible windows of the game while a batch renders."""

    def __init__(self) -> None:
        self.seen: set[str] = set()
        self.hidden = self.looks = 0
        self._done = threading.Event()
        self._thread = threading.Thread(target=self._watch, daemon=True)

    def __enter__(self) -> "Windows":
        self._thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self._done.set()
        self._thread.join()

    def _watch(self) -> None:
        import ctypes
        from ctypes import wintypes

        user = ctypes.WinDLL("user32")
        callback = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        user.EnumWindows.argtypes = [callback, wintypes.LPARAM]
        user.IsWindowVisible.argtypes = [wintypes.HWND]
        user.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]

        def look(window: int, _: int) -> bool:
            title = ctypes.create_unicode_buffer(256)
            user.GetWindowTextW(window, title, 256)
            if title.value.startswith("Minecraft"):
                if user.IsWindowVisible(window):
                    self.seen.add(title.value)
                else:
                    self.hidden += 1
            return True

        each = callback(look)
        while not self._done.wait(0.05):
            user.EnumWindows(each, 0)
            self.looks += 1


# --- input files


def editor_state(path: Path, **visuals: object) -> None:
    pose = {"position": [0.5, FLOOR + 0.2, 7], "yaw": 180.0, "pitch": 4.0, "roll": 0.0}
    keys = {
        str(tick): {**pose, "type": "camera", "interpolation_type": "SMOOTH"} for tick in (0, 150)
    }
    track = {"keyframeType": "CAMERA", "enabled": True, "customColour": 0, "keyframesByTick": keys}
    look = {
        "showHotbar": False,
        "showChat": False,
        "renderNametags": False,
        "ruleOfThirdsGuide": False,
        "centerGuide": False,
        "cameraPath": False,
        "overrideFov": True,
        "overrideFovAmount": 60.0,
        "overrideTimeOfDay": 6000,
        "overrideWeatherMode": "CLEAR",
        "sizing": "CHANGE_ASPECT_RATIO",
        "changeAspectRatio": "ASPECT_16_9",
    }
    timeline = {
        "name": "Scene",
        "keyframeTracks": [track],
        "exportStartTicks": -1,
        "exportEndTicks": -1,
    }
    path.write_text(
        json.dumps({"replayVisuals": look | visuals, "scenes": [timeline], "sceneIndex": 0})
    )


def shot(
    name: str,
    folder: str | None = None,
    *,
    profile: str = "plain",
    state: str = "editor.json",
    **options,
) -> dict:
    fps = options.pop("fps", 60)
    video = options.pop("format", "mp4")
    settings = {
        "width": WIDTH,
        "height": HEIGHT,
        "fps": fps,
        "start_tick": START,
        "end_tick": START + LENGTH,
    }
    data = options.pop("scene", {})
    manifest = {
        "schema_version": 1,
        "external_id": name,
        "renderer": "minecraft.flashback",
        "profile": profile,
        "inputs": {"replay": "replay.zip", "editor_state": state},
        "settings": settings | {"audio": False} | options,
        "output": {"filename": f"{name}.{video}", "format": video},
    }
    if folder:
        assets = {"skin_0": "skins/0.png", "actors": "actors.tsv", "blocks": "blocks.txt"}
        manifest["extensions"] = example.extension(folder, assets, **data)
    return manifest


# --- pictures


def frames(path: Path, layout: str = "rgb24") -> np.ndarray:
    with av.open(str(path)) as video:
        return np.stack(
            [frame.to_ndarray(format=layout) for frame in video.decode(video=0)]
        ).astype(np.int16)


def mask(picture: np.ndarray, color: str) -> np.ndarray:
    r, g, b = picture[..., 0], picture[..., 1], picture[..., 2]
    return {
        "red": (r > 60) & (g < r / 3) & (b < r / 3),
        "magenta": (r > 60) & (b > 60) & (g < r / 3) & (abs(r - b) < 60),
        "gold": (r > 150) & (g > r * 0.6) & (b < r * 0.45),
        "emerald": (g > 110) & (r < g * 0.55) & (b < g * 0.75),
    }[color]


def middle(picture: np.ndarray, color: str) -> tuple[float, float]:
    y, x = np.nonzero(mask(picture, color))
    return (float(x.mean()), float(y.mean())) if len(x) else (math.nan, math.nan)


def difference(a: np.ndarray, b: np.ndarray) -> float:
    return float(np.abs(a[..., :3] - b[..., :3]).mean())


def column(x: float, width: float = 1.2) -> slice:
    """The part of the picture that shows a one block wide thing at this X and Z = -2."""
    scale = HEIGHT / 2 / math.tan(math.radians(30)) / 9
    return slice(
        int(WIDTH / 2 + (x - 0.5 - width / 2) * scale),
        int(WIDTH / 2 + (x - 0.5 + width / 2) * scale),
    )


def main() -> None:
    parser = argparse.ArgumentParser()
    for name in ("frameport", "game", "java", "replay", "provider", "work"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    args = parser.parse_args()
    work = args.work.resolve()
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir(parents=True)
    environment = {**os.environ, "FRAMEPORT_HOME": str(work / "home")}

    def frameport(*command: object, codes: tuple[int, ...] = (0,)) -> dict:
        line = [str(args.frameport.resolve()), *map(str, command), "--json"]
        result = subprocess.run(
            line, env=environment, capture_output=True, text=True, encoding="utf-8", cwd=work
        )
        if result.returncode not in codes:
            sys.exit(
                f"{' '.join(line)}\nended with {result.returncode}\n{result.stdout}\n{result.stderr}"
            )
        return json.loads(result.stdout or "null")

    def render(name: str, *shots: dict) -> dict[str, dict]:
        file = work / f"{name}.json"
        file.write_text(
            json.dumps({"schema_version": 1, "external_id": name, "shots": list(shots)}, indent=1)
        )
        report = frameport("validate", file, "--output", work / "out", codes=(0, 2, 3, 4, 5, 6, 7))
        print(json.dumps(report, indent=1))
        batch = frameport("submit", file, "--output", work / "out")
        print(f"rendering {name}", flush=True)
        started = time.monotonic()
        line = [str(args.frameport.resolve()), "watch", "--batch", batch["batch_id"], "--jsonl"]
        with Windows() as windows:
            subprocess.run(line, env=environment, cwd=work)
        print(f"{name} took {time.monotonic() - started:.0f} seconds", flush=True)
        if name == "shown":
            check(bool(windows.seen), f"the game shows its window if asked to: {windows.seen}")
        else:
            check(
                not windows.seen and windows.hidden > 0,
                f"{name}: no visible window of the game in {windows.looks} looks: {windows.seen}, "
                f"the hidden one was there {windows.hidden} times",
            )
        return {job["external_id"]: frameport("jobs", "get", job["id"]) for job in batch["jobs"]}

    shutil.copy(args.replay, work / "replay.zip")
    editor_state(work / "editor.json")
    editor_state(work / "cutout.json", renderSky=False, renderBlocks=False, renderEntities=True)
    # Every scene uses the same file names.
    example.write_scene(work / "a", (1, FLOOR, -2), LENGTH, RED, "gold_block")
    example.write_scene(work / "b", (1, FLOOR, -2), LENGTH, MAGENTA, "emerald_block")
    shutil.copytree(work / "a", work / "broken")
    (work / "broken/actors.tsv").write_text("skin_7\twide\t0,1,-60,-2,0\n")

    frameport("settings", "set", "roles", '{"controller":true,"worker":true}')
    frameport("settings", "set", "discovery", "false")
    installation = {
        "source_instance": str(args.game.resolve()),
        "java_executable": str(args.java.resolve()),
        "extra_jvm_args": [],
    }
    frameport("settings", "set", "flashback", json.dumps(installation))
    print(json.dumps(frameport("capabilities"), indent=1), flush=True)

    def mod(path: Path) -> dict:
        return frameport("assets", "import", path.resolve(), "--kind", "mod")["entry"]

    provider = mod(args.provider)
    profile = {
        "schema_version": 1,
        "name": "plain",
        "renderer": "minecraft.flashback",
        "runtime": {
            "minecraft": "26.3",
            "fabric_loader": "0.19.5",
            "java_major": 25,
            "memory_mb": 3072,
        },
        "mods": [provider],
        "game": {"render_distance": 6, "clouds": "off"},
        "export": {
            "width": WIDTH,
            "height": HEIGHT,
            "fps": 60,
            "bitrate": 12_000_000,
            "codec": "h264",
            "encoder": {"policy": "prefer_software"},
            "audio": False,
            "warmup_frames": 10,
            "supersampling": False,
        },
    }

    def save(document: dict) -> None:
        file = work / f"profile-{document['name']}.json"
        file.write_text(json.dumps(document))
        frameport("profiles", "save", file)

    save(profile)
    done = render(
        "scenes",
        shot("one", "a", scene={"actor_speed": 1, "retain_replay_cast": True}, camera_track=True),
        shot("two", "b", scene={"actor_speed": 0.5, "retain_replay_cast": False}, warmup_frames=35),
        shot("broken", "broken"),
        shot("plain"),
        shot("one-15", "a", scene={"actor_speed": 1, "retain_replay_cast": True}, fps=15),
        shot(
            "cutout",
            "a",
            state="cutout.json",
            format="mov",
            codec="prores",
            transparent=True,
            fps=15,
        ),
        shot(
            "depth",
            "a",
            format="mov",
            codec="prores",
            fps=15,
            depth_range=DEPTH_RANGE,
            **{"pass": "depth"},
        ),
    )
    for name, job in done.items():
        (work / f"job-{name}.json").write_text(json.dumps(job, indent=1))
        expected = "failed" if name == "broken" else "completed"
        check(job["state"] == expected, f"{name} is {job['state']}: {json.dumps(job.get('error'))}")
    out = work / "out"
    if all((out / f"{name}.mp4").is_file() for name in ("one", "two", "plain", "one-15")):
        staged(out)
    if (out / "cutout.mov").is_file():
        cutout(frames(out / "cutout.mov", "rgba"))
    if (out / "depth.mov").is_file():
        depth(frames(out / "depth.mov"))

    frameport("settings", "set", "hide_game_window", "false")
    done = render("shown", shot("plain-shown"))
    state = done["plain-shown"]["state"]
    check(state == "completed", f"plain-shown is {state}")
    if all((out / f"{name}.mp4").is_file() for name in ("plain", "plain-shown")):
        shown, hidden = frames(out / "plain-shown.mp4"), frames(out / "plain.mp4")
        off = difference(shown, hidden) if shown.shape == hidden.shape else math.inf
        check(off < 1.5, f"the video is the same with a visible window, {off:.2f} off")
    frameport("settings", "set", "hide_game_window", "true")

    # Two games: each shot is loaded while the one before it renders.
    frameport("settings", "set", "spare_game", "on")
    done = render(
        "early",
        shot("one-early", "a", scene={"actor_speed": 1, "retain_replay_cast": True}),
        shot(
            "two-early",
            "b",
            scene={"actor_speed": 0.5, "retain_replay_cast": False},
            warmup_frames=35,
        ),
        shot("plain-early"),
        shot("one-early-2", "a", scene={"actor_speed": 1, "retain_replay_cast": True}),
    )
    waited = {}
    for name, job in done.items():
        (work / f"job-{name}.json").write_text(json.dumps(job, indent=1))
        check(
            job["state"] == "completed", f"{name} is {job['state']}: {json.dumps(job.get('error'))}"
        )
        if job["state"] != "completed":
            continue
        waited[name] = json.loads((out / f"{name}.json").read_text())["timing"].get("held_ms")
        alone, early = (frames(out / f"{n}.mp4") for n in (name.split("-")[0], name))
        off = difference(early, alone) if early.shape == alone.shape else math.inf
        check(off < 1.5, f"{name} is the same as without a second game, {off:.2f} off")
    check(any(waited.values()), f"a loaded shot waited for the one before it: {waited}")
    frameport("settings", "set", "spare_game", "off")

    shader = frameport(
        "assets", "import", Path(__file__).resolve().parent / "shaders", "--kind", "shader"
    )
    mods = [mod(path) for path in sorted((args.game / "profile-mods").glob("*.jar"))]
    content = shader.get("content", shader)
    save(
        profile
        | {
            "name": "shaded",
            "mods": [provider, *mods],
            "shader": {"enabled": True, "content": content},
        }
    )
    done = render(
        "shadows",
        shot("shaded", "a", profile="shaded", fps=15),
        shot("shaded-plain", profile="shaded", fps=15),
    )
    for name, job in done.items():
        (work / f"job-{name}.json").write_text(json.dumps(job, indent=1))
        check(
            job["state"] == "completed", f"{name} is {job['state']}: {json.dumps(job.get('error'))}"
        )
    if all((out / f"{name}.mp4").is_file() for name in done):
        shadows(frames(out / "shaded.mp4"), frames(out / "shaded-plain.mp4"))
    frameport("service", "stop")
    sys.exit(f"{len(FAILED)} checks failed." if FAILED else 0)


def staged(out: Path) -> None:
    one, two, plain, slow = (
        frames(out / f"{name}.mp4") for name in ("one", "two", "plain", "one-15")
    )
    for name, video, count in (
        ("one", one, 120),
        ("two", two, 120),
        ("plain", plain, 120),
        ("one-15", slow, 30),
    ):
        check(len(video) == count, f"{name} has {len(video)} of {count} frames")
    for name, video, actor, block in (
        ("one", one, "red", "gold"),
        ("two", two, "magenta", "emerald"),
    ):
        for color in (actor, block):
            first, last = int(mask(video[0], color).sum()), int(mask(video[-1], color).sum())
            check(
                first > 150 and abs(first - last) < first / 2,
                f"{name}: {color} from the first frame, {first} to {last}",
            )
    for color in ("red", "magenta", "gold", "emerald"):
        check(
            int(mask(plain, color).sum(axis=(1, 2)).max()) < 20, f"plain has nothing {color} left"
        )
    check(int(mask(two, "red").sum(axis=(1, 2)).max()) < 20, "two has nothing from one")

    first, last = middle(one[0], "red")[0], middle(one[-1], "red")[0]
    half = middle(two[-1], "magenta")[0]
    check(last - first > 120, f"the figure walks, from {first:.0f} to {last:.0f}")
    check(
        abs((half - first) / (last - first) - 0.5) < 0.05,
        f"the other one is half as fast, up to {half:.0f}",
    )
    gaps = [
        math.dist(middle(one[i * 4], "red"), middle(slow[i], "red"))
        for i in range(min(len(slow), 30))
    ]
    check(
        max(gaps) < 1.0,
        f"15 and 60 frames per second show the same poses, {max(gaps):.2f} pixels apart",
    )

    player, pig = column(-3.5), column(-6.5, 1.6)
    kept, hidden = (
        difference(one[60][:, player], plain[60][:, player]),
        difference(two[60][:, player], plain[60][:, player]),
    )
    check(
        kept < 1.5 and hidden > 4,
        f"the recorded player stays in one and is gone in two: {kept:.2f}, {hidden:.2f}",
    )
    same = difference(two[60][:, pig], plain[60][:, pig])
    check(same < 1.5, f"the recorded pig stays in two: {same:.2f}")

    track = json.loads((out / "one.files/camera.json").read_text())
    check(len(track["frames"]) == len(one), f"the camera track has {len(track['frames'])} frames")
    check(
        track["start_tick"] == START and abs(track["frames"][0]["tick"] - START) < 1e-6,
        "it starts at the right tick",
    )
    worst = 0.0
    for index, frame in enumerate(track["frames"]):
        x, y, z, w = frame["rotation"]
        turn = np.array(
            [
                [1 - 2 * (y * y + z * z), 2 * (x * y - z * w), 2 * (x * z + y * w)],
                [2 * (x * y + z * w), 1 - 2 * (x * x + z * z), 2 * (y * z - x * w)],
                [2 * (x * z - y * w), 2 * (y * z + x * w), 1 - 2 * (x * x + y * y)],
            ]
        )
        # The figure walks 5 blocks in the shot. Its middle is almost one block above the floor.
        actor = np.array([1 + 5 * (frame["tick"] - START) / LENGTH, FLOOR + 0.95, -2])
        seen = turn.T @ (actor - np.array(frame["position"]))
        scale = HEIGHT / 2 / math.tan(math.radians(frame["fov"] / 2))
        expected = (WIDTH / 2 + seen[0] / -seen[2] * scale, HEIGHT / 2 - seen[1] / -seen[2] * scale)
        worst = max(worst, abs(expected[0] - middle(one[index], "red")[0]))
    check(
        worst < 5,
        f"the camera track puts the figure where the picture shows it, {worst:.1f} pixels off",
    )


def cutout(video: np.ndarray) -> None:
    alpha = video[10][..., 3]
    figure = mask(video[10], "red") & (alpha > 200)
    check(
        int(figure.sum()) > 150, f"the figure is opaque in the cut-out: {int(figure.sum())} pixels"
    )
    check(
        float((alpha < 10).mean()) > 0.5,
        f"{float((alpha < 10).mean()):.0%} of the cut-out is transparent",
    )


def depth(video: np.ndarray) -> None:
    """Compares the gray of the floor with its distance."""
    picture, scale = video[10], HEIGHT / 2 / math.tan(math.radians(30))
    worst = 0.0
    for row in range(HEIGHT // 2 + 40, HEIGHT, 10):
        below = math.atan((row + 0.5 - HEIGHT / 2) / scale)
        ray = 1.82 / math.sin(below + math.radians(4))
        distance = ray * math.cos(below)
        worst = max(worst, abs(float(picture[row, -40, 0]) / 255 * DEPTH_RANGE - distance))
    check(worst < 0.3, f"the gray of the floor is its distance, {worst:.2f} blocks off")
    check(int(picture[:40].min()) > 250, "the sky is white and has no clouds")
    figure = float(picture[HEIGHT // 2, 350:480].min())
    check(abs(figure / 255 * DEPTH_RANGE - 8.6) < 0.8, "the figure is as far away as it should be")


def shadows(video: np.ndarray, plain: np.ndarray) -> None:
    half = HEIGHT // 2
    for name, part, empty in (
        ("picture", video[:, :half], plain[:, :half]),
        ("shadow pass", video[:, half:], plain[:, half:]),
    ):
        sizes = mask(part, "red").sum(axis=(1, 2))
        check(
            int(sizes.min()) > 15,
            f"the figure is in the {name} of every frame, {sizes.min()} to {sizes.max()} pixels",
        )
        check(
            int(mask(empty, "red").sum(axis=(1, 2)).max()) < 5,
            f"the {name} of the plain shot has no figure",
        )
    main = np.array([middle(frame[:half], "red")[0] for frame in video])
    shadow = np.array([middle(frame[half:], "red")[0] for frame in video])
    fit = np.polyfit(main, shadow, 1)
    off = float(np.abs(np.polyval(fit, main) - shadow).max())
    check(
        abs(shadow[-1] - shadow[0]) > 30 and off < 4,
        f"the shadow follows the figure, {off:.1f} pixels off a line",
    )


if __name__ == "__main__":
    main()
