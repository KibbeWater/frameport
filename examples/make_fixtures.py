#!/usr/bin/env python3
"""Write the synthetic inputs in assets/.

They only work with the simulated renderer. A real render needs a replay and an
editor state that Flashback saved. The output is the same on every machine.
"""

import json
import zipfile
from pathlib import Path

ASSETS = Path(__file__).resolve().parent / "assets"
TICKS = 200


def write_zip(path: Path, files: dict[str, bytes]) -> None:
    with zipfile.ZipFile(path, "w") as archive:
        for name, data in files.items():
            # The defaults would record the time and the operating system.
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.create_system = 3
            info.external_attr = 0o644 << 16
            archive.writestr(info, data)


def camera(tick: int) -> dict[str, float]:
    """A slow half circle around the origin, looking at it."""
    part = tick / TICKS
    z = round(12 * part * (1 - part), 3)
    return {"tick": tick, "x": round(16 * part - 8, 3), "y": 70, "z": z, "yaw": round(180 * part, 3)}


def main() -> None:
    ASSETS.mkdir(exist_ok=True)
    metadata = {"synthetic": True, "name": "Frameport example", "total_ticks": TICKS}
    write_zip(
        ASSETS / "replay.zip",
        {"metadata.json": json.dumps(metadata).encode(), "chunk.bin": bytes(range(256)) * 4},
    )
    track = {"synthetic": True, "keyframes": [camera(tick) for tick in range(0, TICKS + 1, 40)]}
    text = json.dumps(track, indent=2) + "\n"
    (ASSETS / "camera.json").write_bytes(text.encode())


if __name__ == "__main__":
    main()
