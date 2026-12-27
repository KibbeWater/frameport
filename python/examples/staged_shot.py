"""Render a shot that a mod in the profile stages.

The files of a scene often live in places that other tools overwrite, such as
one shared ``cast.tsv`` with absolute paths to skins. This copies them into a
directory for the shot, replaces the paths with names, and submits the result.
Nothing in it points to this computer afterwards.

    python staged_shot.py intro-shot-003-v2 --profile vertical --worker desktop \\
        --provider com.example.staging --replay town.zip --editor-state camera.json \\
        --ticks 40 120 --cast run/cast.tsv --set out/shot.mp4.set \\
        --actors out/shot.mp4.actors --retain out/shot.mp4.retain \\
        --option actor_speed=0.85 --option crowd=true --output renders

Import :func:`stage` to build batches from your own code. The names of the
assets and options are an agreement between this script and the mod. Frameport
does not look at them.
"""

from __future__ import annotations

import argparse
import json
import shutil
import sys
import tempfile
from pathlib import Path
from typing import Any

from frameport import Client, FrameportError

SCENE = "dev.frameport.scene"
PNG = b"\x89PNG\r\n\x1a\n"


def snapshot_cast(cast: Path, scene: Path) -> dict[str, str]:
    """Copies a cast and its skins into ``scene``. Returns assets by name.

    The first column of each line is the path of a skin. It becomes the name of
    an asset. Everything after the first tab stays exactly as it is.
    """
    text = cast.read_bytes().decode("utf-8")
    skins: dict[Path, str] = {}
    lines = []
    for number, line in enumerate(text.splitlines(keepends=True), start=1):
        if not line.strip():
            lines.append(line)
            continue
        skin, tab, rest = line.partition("\t")
        if not tab:
            raise ValueError(f"line {number} of the cast has no columns")
        path = (cast.parent / skin).resolve()
        if path not in skins:
            data = path.read_bytes()
            if not data.startswith(PNG):
                raise ValueError(f"the skin in line {number} of the cast is not a PNG")
            name = f"skin_{len(skins)}"
            (scene / f"{name}.png").write_bytes(data)
            skins[path] = name
        lines.append(f"{skins[path]}\t{rest}")
    (scene / "cast.tsv").write_bytes("".join(lines).encode("utf-8"))
    return {"cast": "cast.tsv", **{name: f"{name}.png" for name in skins.values()}}


def stage(
    root: Path,
    name: str,
    *,
    profile: str,
    provider: str,
    replay: Path,
    editor_state: Path,
    ticks: tuple[int, int],
    provider_api: int = 1,
    options: dict[str, Any] | None = None,
    cast: Path | None = None,
    blocks: Path | None = None,
    actors: Path | None = None,
    retain: Path | None = None,
    settings: dict[str, Any] | None = None,
    file_format: str = "mp4",
) -> dict[str, Any]:
    """Collects one shot below ``root`` and returns its manifest.

    The paths in it are relative to ``root``. Pass that as ``base_dir``, also
    for a batch of several shots. Files that do not exist may be left out. An
    earlier directory of the same shot is replaced once everything was read.
    """
    if not name or name in (".", "..") or any(c in name for c in "/\\:"):
        raise ValueError("the name of a shot cannot be a path")
    root.mkdir(parents=True, exist_ok=True)
    target = root / name
    if target.exists() and not {p.name for p in target.iterdir()} <= {"camera.json", "scene"}:
        raise ValueError(f"{target} holds other files, so choose another name or --stage")
    with tempfile.TemporaryDirectory(prefix=".staging-", dir=root) as building:
        directory = Path(building) / name
        scene = directory / "scene"
        scene.mkdir(parents=True)
        shutil.copyfile(editor_state, directory / "camera.json")
        assets = snapshot_cast(cast, scene) if cast else {}
        for asset, path in (("set", blocks), ("actors", actors)):
            if path and path.exists():
                shutil.copyfile(path, scene / asset)
                assets[asset] = asset
        if target.exists():
            shutil.rmtree(target)
        directory.replace(target)
    options = dict(options or {})
    if retain:
        # Only whether this file exists has a meaning.
        options["retain_replay_cast"] = retain.exists()

    manifest = {
        "schema_version": 1,
        "external_id": name,
        "renderer": "minecraft.flashback",
        "profile": profile,
        "inputs": {
            # Large, and never changed by anyone. So it is not copied.
            "replay": str(replay.resolve()),
            "editor_state": f"{name}/camera.json",
        },
        "settings": {
            "width": 1080,
            "height": 1920,
            "fps": 60,
            "audio": False,
            **(settings or {}),
            "start_tick": ticks[0],
            "end_tick": ticks[1],
        },
        "output": {"filename": f"{name}.{file_format}", "format": file_format},
        "extensions": {
            SCENE: {
                "version": 1,
                "required": True,
                "data": {"provider": provider, "provider_api": provider_api, "options": options},
                "assets": {key: f"{name}/scene/{file}" for key, file in assets.items()},
            }
        },
    }
    text = json.dumps(manifest, indent=2, ensure_ascii=False)
    (root / f"{name}.json").write_text(text, encoding="utf-8")
    return manifest


def option(text: str) -> tuple[str, Any]:
    """``speed=0.85`` is a number, ``name=clear`` is text."""
    name, equals, value = text.partition("=")
    if not equals:
        raise argparse.ArgumentTypeError("write it as name=value")
    try:
        return name, json.loads(value)
    except json.JSONDecodeError:
        return name, value


def render(client: Client, manifest: dict[str, Any], args: argparse.Namespace) -> int:
    where = {"output_dir": args.output, "worker": args.worker, "base_dir": args.stage}
    report = client.validate(manifest, **where)
    for note in [*report.warnings, *report.unverified]:
        print(f"note: {note}", file=sys.stderr)
    for problem in report.errors:
        print(f"{problem.code}: {problem.message}", file=sys.stderr)
    if not report.valid:
        return 1
    job = client.wait(client.submit(manifest, **where).jobs[0].id)
    if job.artifacts is None:
        reason = job.error.message if job.error else job.state
        print(f"{job.id} did not complete: {reason}", file=sys.stderr)
        return 1
    for path in (job.artifacts.video, job.artifacts.report, *job.artifacts.files):
        print(path)
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Render a shot that a mod stages.")
    parser.add_argument("name", help="external ID and file name, for example intro-shot-003-v2")
    parser.add_argument("--profile", required=True)
    parser.add_argument("--provider", required=True)
    parser.add_argument("--provider-api", type=int, default=1)
    parser.add_argument("--replay", type=Path, required=True)
    parser.add_argument("--editor-state", type=Path, required=True)
    parser.add_argument("--ticks", type=int, nargs=2, required=True, metavar=("START", "END"))
    parser.add_argument("--cast", type=Path)
    parser.add_argument("--set", type=Path, dest="blocks")
    parser.add_argument("--actors", type=Path)
    parser.add_argument("--retain", type=Path, help="recorded players stay if this file exists")
    parser.add_argument("--option", type=option, action="append", default=[])
    parser.add_argument("--setting", type=option, action="append", default=[])
    parser.add_argument("--format", choices=["mp4", "mov"], default="mp4")
    parser.add_argument("--stage", type=Path, default=Path("staged"))
    parser.add_argument("--output", type=Path, default=Path("renders"))
    parser.add_argument("--worker")
    parser.add_argument("--dry-run", action="store_true", help="only write the manifest")
    args = parser.parse_args()

    manifest = stage(
        args.stage,
        args.name,
        profile=args.profile,
        provider=args.provider,
        provider_api=args.provider_api,
        replay=args.replay,
        editor_state=args.editor_state,
        ticks=(args.ticks[0], args.ticks[1]),
        options=dict(args.option),
        cast=args.cast,
        blocks=args.blocks,
        actors=args.actors,
        retain=args.retain,
        settings=dict(args.setting),
        file_format=args.format,
    )
    if args.dry_run:
        print(args.stage / f"{args.name}.json")
        return 0
    with Client() as client:
        return render(client, manifest, args)


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (FrameportError, OSError, ValueError) as error:
        sys.exit(str(error))
