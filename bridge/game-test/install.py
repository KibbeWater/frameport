#!/usr/bin/env python3
"""Downloads Minecraft, Fabric and the mods from their official sites.

    python install.py FOLDER

FOLDER then looks like the game folder of the official launcher. Nothing in it
may be redistributed.
"""

import hashlib
import json
import sys
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
VERSIONS = "https://piston-meta.mojang.com/mc/game/version_manifest_v2.json"
FABRIC = "https://meta.fabricmc.net/v2/versions/loader"
OBJECTS = "https://resources.download.minecraft.net"
SYSTEM = {"win32": "windows", "darwin": "osx"}.get(sys.platform, "linux")


def settings(path: Path) -> dict[str, str]:
    lines = (
        line.split("=", 1)
        for line in path.read_text().splitlines()
        if "=" in line and line[:1] != "#"
    )
    return {name.strip(): value.strip() for name, value in lines}


def download(url: str, target: Path, algorithm: str = "", digest: str = "") -> bytes:
    if target.is_file():
        data = target.read_bytes()
        if not digest or hashlib.new(algorithm, data).hexdigest() == digest:
            return data
    for attempt in range(4):
        try:
            request = urllib.request.Request(url, headers={"User-Agent": "frameport-game-test"})
            data = urllib.request.urlopen(request, timeout=60).read()
            break
        except OSError:
            if attempt == 3:
                raise
    if digest and hashlib.new(algorithm, data).hexdigest() != digest:
        raise SystemExit(f"{url} has another digest than expected.")
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_bytes(data)
    return data


def allowed(library: dict) -> bool:
    if "rules" not in library:
        return True
    result = False
    for rule in library["rules"]:
        if rule.get("os", {}).get("name", SYSTEM) == SYSTEM:
            result = rule["action"] == "allow"
    return result


def maven(name: str) -> str:
    group, artifact, version, *classifier = name.split(":")
    file = "-".join([artifact, version, *classifier])
    return f"{group.replace('.', '/')}/{artifact}/{version}/{file}.jar"


def modrinth(version: str, folder: Path) -> None:
    info = json.loads(
        download(f"https://api.modrinth.com/v2/version/{version}", folder / f"{version}.json")
    )
    file = next(file for file in info["files"] if file["primary"])
    download(file["url"], folder / file["filename"], "sha512", file["hashes"]["sha512"])


def main() -> None:
    root = Path(sys.argv[1])
    gradle = settings(ROOT / "bridge/gradle.properties")
    release = settings(ROOT / "packaging/release.env")
    minecraft, loader, api = (
        gradle["minecraft_version"],
        gradle["loader_version"],
        gradle["fabric_api_version"],
    )

    listed = json.loads(download(VERSIONS, root / "version_manifest.json"))["versions"]
    entry = next(version for version in listed if version["id"] == minecraft)
    folder = root / "versions" / minecraft
    game = json.loads(download(entry["url"], folder / f"{minecraft}.json", "sha1", entry["sha1"]))
    client = game["downloads"]["client"]
    jobs = [(client["url"], folder / f"{minecraft}.jar", "sha1", client["sha1"])]
    for library in filter(allowed, game["libraries"]):
        file = library["downloads"]["artifact"]
        jobs.append((file["url"], root / "libraries" / file["path"], "sha1", file["sha1"]))

    name = f"fabric-loader-{loader}-{minecraft}"
    profile = f"{FABRIC}/{minecraft}/{loader}/profile/json"
    fabric = json.loads(download(profile, root / "versions" / name / f"{name}.json"))
    for library in fabric["libraries"]:
        path = maven(library["name"])
        jobs.append(
            (library["url"] + path, root / "libraries" / path, "sha1", library.get("sha1", ""))
        )

    index = game["assetIndex"]
    index_file = root / "assets/indexes" / f"{index['id']}.json"
    for item in json.loads(download(index["url"], index_file, "sha1", index["sha1"]))[
        "objects"
    ].values():
        path = f"{item['hash'][:2]}/{item['hash']}"
        jobs.append((f"{OBJECTS}/{path}", root / "assets/objects" / path, "sha1", item["hash"]))

    mods = root / "mods"
    jobs.append(
        (release["FLASHBACK_URL"], mods / "flashback.jar", "sha512", release["FLASHBACK_SHA512"])
    )
    path = maven(f"net.fabricmc.fabric-api:fabric-api:{api}")
    url = f"https://maven.fabricmc.net/{urllib.parse.quote(path)}"
    jobs.append((url, mods / f"fabric-api-{api}.jar", "", ""))
    with ThreadPoolExecutor(32) as pool:
        list(pool.map(lambda job: download(*job), dict.fromkeys(jobs)))

    # Not part of the installation: a profile brings these.
    for version in (gradle["iris_version"], gradle["sodium_version"]):
        modrinth(version, root / "profile-mods")
    print(f"Minecraft {minecraft} with Fabric Loader {loader} is in {root}. {len(jobs)} files.")


if __name__ == "__main__":
    main()
