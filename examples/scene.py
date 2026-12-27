#!/usr/bin/env python3
"""Write a small scene for the example provider, and a shot that uses it.

    python3 scene.py staged-v1 --at 10 64 -3 --replay town.zip --editor-state camera.json \\
        --ticks 40 80 --profile staged

A figure in one plain colour walks five blocks east from the place given with
--at, past a small tower. Choose a place that the camera sees. The profile
needs the example mod from the release. Uses only the standard library.
"""

import argparse
import json
import struct
import zlib
from pathlib import Path


def write_skin(path: Path, color: tuple[int, int, int]) -> None:
    """A player skin of 64 by 64 pixels in one colour."""

    def chunk(kind: bytes, data: bytes) -> bytes:
        return (
            struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))
        )

    row = b"\0" + bytes([*color, 255]) * 64
    header = struct.pack(">IIBBBBB", 64, 64, 8, 6, 0, 0, 0)
    data = chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(row * 64)) + chunk(b"IEND", b"")
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + data)


def write_scene(
    folder: Path, at: tuple[int, int, int], ticks: int, color: tuple[int, int, int], block: str
) -> dict[str, str]:
    """Returns the assets by name, with paths relative to ``folder``."""
    (folder / "skins").mkdir(parents=True)
    write_skin(folder / "skins/0.png", color)
    x, y, z = at
    path = f"0,{x},{y},{z},-90;{ticks},{x + 5},{y},{z},-90"
    (folder / "actors.tsv").write_text(f"skin_0\twide\t{path}\n", encoding="utf-8")
    tower = [f"{x + i} {y + j} {z - 5} {block}" for i in range(2) for j in range(3)]
    (folder / "blocks.txt").write_text("\n".join(tower) + "\n", encoding="utf-8")
    return {"skin_0": "skins/0.png", "actors": "actors.tsv", "blocks": "blocks.txt"}


def extension(folder: str, assets: dict[str, str], **options: object) -> dict[str, object]:
    return {
        "dev.frameport.scene": {
            "version": 1,
            "required": True,
            "data": {"provider": "dev.frameport.example", "provider_api": 1, "options": options},
            "assets": {name: f"{folder}/{file}" for name, file in assets.items()},
        }
    }


def main() -> None:
    parser = argparse.ArgumentParser(description="Write a small scene and a shot that uses it.")
    parser.add_argument("name", help="external ID, file name and folder")
    parser.add_argument("--at", type=int, nargs=3, required=True, metavar=("X", "Y", "Z"))
    parser.add_argument("--replay", type=Path, required=True)
    parser.add_argument("--editor-state", type=Path, required=True)
    parser.add_argument("--ticks", type=int, nargs=2, required=True, metavar=("START", "END"))
    parser.add_argument("--profile", required=True)
    args = parser.parse_args()
    start, end = args.ticks
    assets = write_scene(Path(args.name), tuple(args.at), end - start, (225, 15, 15), "gold_block")
    settings = {
        "width": 1080,
        "height": 1920,
        "fps": 60,
        "start_tick": start,
        "end_tick": end,
        "audio": False,
    }
    shot = {
        "schema_version": 1,
        "external_id": args.name,
        "renderer": "minecraft.flashback",
        "profile": args.profile,
        "inputs": {
            "replay": str(args.replay.resolve()),
            "editor_state": str(args.editor_state.resolve()),
        },
        "settings": settings,
        "output": {"filename": f"{args.name}.mp4", "format": "mp4"},
        "extensions": extension(args.name, assets, actor_speed=1, retain_replay_cast=True),
    }
    file = Path(f"{args.name}.json")
    file.write_text(json.dumps(shot, indent=2) + "\n", encoding="utf-8")
    print(file)


if __name__ == "__main__":
    main()
