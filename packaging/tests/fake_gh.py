#!/usr/bin/env python3
"""Stands in for `gh` and `curl` in test_publish.py. Keeps releases in a folder."""

import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

STATE = Path(os.environ["FAKE_GITHUB"])
RELEASES = STATE / "releases.json"


def load():
    return json.loads(RELEASES.read_text())


def save(releases):
    RELEASES.write_text(json.dumps(releases))


def digest(path):
    return "sha256:" + hashlib.sha256(Path(path).read_bytes()).hexdigest()


def flag(args, name):
    return args[args.index(name) + 1] if name in args else None


def jq(value, args):
    query = flag(args, "--jq")
    subprocess.run(["jq", "-r", "-c", query], input=json.dumps(value), text=True, check=True)


def api(args):
    path = next(a for a in args if a.startswith("repos/"))
    if "/git/ref/tags/" in path:
        jq({"object": {"type": "commit", "sha": (STATE / "tag").read_text()}}, args)
    elif "/releases" in path:
        jq(load(), args)
    else:
        sys.exit(f"unexpected call: {path}")


def release(args):
    action, tag, *rest = args
    releases = load()
    found = next((r for r in releases if r["tag_name"] == tag), None)
    if action == "create":
        assert found is None and "--draft" in rest and "--verify-tag" in rest
        prerelease = "--prerelease" in rest
        releases.append({"tag_name": tag, "draft": True, "prerelease": prerelease, "assets": []})
    else:
        assert found and found["draft"], "a published release was changed"
        if action == "upload":
            name = Path(rest[0]).name
            assert all(a["name"] != name for a in found["assets"])
            found["assets"].append({"name": name, "state": "uploaded", "digest": digest(rest[0])})
            (STATE / "files" / name).write_bytes(Path(rest[0]).read_bytes())
        elif action == "delete-asset":
            found["assets"] = [a for a in found["assets"] if a["name"] != rest[0]]
        elif action == "edit":
            assert "--draft=false" in rest
            found["draft"] = False
            found["latest"] = "--latest=true" in rest
    save(releases)


def curl(args):
    assert not any("oken" in a for a in args)
    name = args[-1].rsplit("/", 1)[1]
    Path(flag(args, "--output")).write_bytes((STATE / "files" / name).read_bytes())


if Path(sys.argv[0]).name == "curl":
    curl(sys.argv[1:])
elif sys.argv[1] == "api":
    api(sys.argv[2:])
else:
    release(sys.argv[2:])
