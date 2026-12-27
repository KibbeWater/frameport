"""Runs publish.sh and feed.sh against a fake GitHub and a local git remote.

    python3 -m unittest discover packaging/tests

Needs jq, git and cargo.
"""

import base64
import hashlib
import json
import os
import shlex
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
PACKAGING = HERE.parent
VERSION = "1.2.0"
SHA = "a" * 40
SCRIPTS = ["publish.sh", "feed.sh", "version.sh", "release.env"]


class Case(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.dir = Path(folder.name)
        self.repo = self.dir / "repo"
        (self.repo / "packaging").mkdir(parents=True)
        for name in SCRIPTS:
            shutil.copy(PACKAGING / name, self.repo / "packaging" / name)
        shutil.copy(PACKAGING.parent / "rust-toolchain.toml", self.repo)
        (self.repo / "bridge").mkdir()
        (self.repo / "python").mkdir()
        self.set_version(VERSION)

        self.github = self.dir / "github"
        (self.github / "files").mkdir(parents=True)
        (self.github / "tag").write_text(SHA)
        self.releases([])
        tools = self.dir / "bin"
        tools.mkdir()
        for name in ["gh", "curl"]:
            (tools / name).symlink_to(HERE / "fake_gh.py")
        self.env = {
            **os.environ,
            "PATH": f"{tools}{os.pathsep}{os.environ['PATH']}",
            "FAKE_GITHUB": str(self.github),
            "GITHUB_REPOSITORY": "example/frameport",
            "GITHUB_SHA": SHA,
            "GITHUB_OUTPUT": str(self.dir / "output"),
        }

    def set_version(self, version):
        self.version = version
        manifest = f'[workspace.package]\nversion = "{version}"\n'
        (self.repo / "Cargo.toml").write_text(manifest)
        (self.repo / "bridge/gradle.properties").write_text(f"version={version}\n")
        (self.repo / "python/pyproject.toml").write_text(f'version = "{version}"\n')
        out = self.repo / "dist/release"
        shutil.rmtree(out, ignore_errors=True)
        out.mkdir(parents=True)
        (self.repo / "dist/notes.md").write_text("notes")
        for name in [f"Frameport-{version}-macos-arm64.zip", f"Frameport-{version}-windows-x64-setup.exe"]:
            content = f"payload {name}".encode()
            (out / f"{hashlib.sha256(content).hexdigest()}.{name}").write_bytes(content)
        names = sorted(p.name for p in out.iterdir())
        sums = [f"{hashlib.sha256((out / n).read_bytes()).hexdigest()}  {n}\n" for n in names]
        (out / "SHA256SUMS").write_text("".join(sums))

    def releases(self, value=None):
        path = self.github / "releases.json"
        if value is not None:
            path.write_text(json.dumps(value))
        return json.loads(path.read_text())

    def run_script(self, *args, ok=True):
        script, *rest = args
        done = subprocess.run(
            [str(self.repo / "packaging" / script), *rest], env=self.env, text=True, capture_output=True
        )
        self.assertEqual(done.returncode == 0, ok, done.stdout + done.stderr)
        return done.stdout + done.stderr


class Publish(Case):
    def test_a_release_is_published_once(self):
        self.run_script("publish.sh", f"v{VERSION}")
        (release,) = self.releases()
        self.assertFalse(release["draft"] or release["prerelease"])
        self.assertTrue(release["latest"])
        self.assertEqual(len(release["assets"]), 3)
        # Running again only checks. The fake refuses every change.
        self.assertIn("already published", self.run_script("publish.sh", f"v{VERSION}"))

    def test_a_draft_is_completed_and_wrong_files_are_replaced(self):
        name = next(p.name for p in (self.repo / "dist/release").iterdir())
        assets = [
            {"name": name, "state": "uploaded", "digest": "sha256:00"},
            {"name": "unknown.txt", "state": "uploaded", "digest": "sha256:00"},
            {"name": "SHA256SUMS", "state": "starter", "digest": None},
        ]
        draft = {"tag_name": f"v{VERSION}", "draft": True, "prerelease": False, "assets": assets}
        self.releases([draft])
        self.run_script("publish.sh", f"v{VERSION}")
        (release,) = self.releases()
        self.assertFalse(release["draft"])
        self.assertNotIn("unknown.txt", [a["name"] for a in release["assets"]])
        self.assertEqual(len(release["assets"]), 3)

    def test_a_published_release_is_never_changed(self):
        published = {
            "tag_name": f"v{VERSION}",
            "draft": False,
            "prerelease": False,
            "assets": [{"name": "SHA256SUMS", "state": "uploaded", "digest": "sha256:00"}],
        }
        self.releases([published])
        self.assertIn("new version", self.run_script("publish.sh", f"v{VERSION}", ok=False))
        self.assertEqual(self.releases(), [published])

    def test_a_moved_tag_or_a_changed_file_stops_everything(self):
        (self.github / "tag").write_text("b" * 40)
        self.run_script("publish.sh", f"v{VERSION}", ok=False)
        (self.github / "tag").write_text(SHA)
        name = next(p for p in (self.repo / "dist/release").iterdir() if p.suffix == ".exe")
        name.write_bytes(b"changed")
        self.run_script("publish.sh", f"v{VERSION}", ok=False)
        self.assertEqual(self.releases(), [])

    def test_only_the_highest_stable_version_is_the_latest(self):
        newer = {"tag_name": "v1.10.0", "draft": False, "prerelease": False, "assets": []}
        self.releases([newer])
        self.run_script("publish.sh", f"v{VERSION}")
        self.assertFalse(self.releases()[1]["latest"])
        self.set_version("2.0.0-beta.1")
        self.run_script("publish.sh", "v2.0.0-beta.1")
        beta = self.releases()[2]
        self.assertTrue(beta["prerelease"])
        self.assertFalse(beta["latest"])


class Feed(Case):
    def setUp(self):
        super().setUp()
        keys = self.dir / "keys"
        manifest = PACKAGING / "tool/Cargo.toml"
        command = [shutil.which("cargo"), "run", "--quiet", "--locked", "--manifest-path", manifest, "--"]
        # The real tool, which only works at its real place.
        cargo = self.dir / "bin/cargo"
        real = shlex.join(map(str, command))
        cargo.write_text(f'#!/bin/sh\nwhile [ "$1" != -- ]; do shift; done\nshift\nexec {real} "$@"\n')
        cargo.chmod(0o755)
        subprocess.run([*command, "feed", "test-keys", keys], check=True)
        (self.repo / "packaging/updates").mkdir()
        shutil.copy(keys / "root.json", self.repo / "packaging/updates/root.json")
        for name in ["online", "targets"]:
            key = base64.b64encode((keys / f"{name}.key").read_bytes()).decode()
            self.env[f"TUF_{name.upper()}_KEY"] = key
        self.remote = self.dir / "remote.git"
        subprocess.run(["git", "init", "--quiet", "--bare", self.remote], check=True)
        self.env["FEED_REMOTE"] = str(self.remote)

    def git(self, *args):
        command = ["git", "-C", self.remote, *args]
        return subprocess.run(command, check=True, text=True, capture_output=True).stdout

    def commits(self):
        return self.git("log", "--format=%s", "update-feed").splitlines()

    def test_channels_only_move_forward(self):
        self.assertIn("Nothing has been released", self.run_script("feed.sh", "refresh"))
        self.run_script("feed.sh", "release")
        self.run_script("feed.sh", "refresh")
        self.run_script("feed.sh", "expiry")
        self.set_version("1.1.9")
        self.run_script("feed.sh", "release")
        self.assertEqual(
            self.commits(), ["chore(updates): renew metadata", f"chore(updates): offer v{VERSION}"]
        )
        output = (self.dir / "output").read_text().split()
        self.assertEqual(output, ["advanced=true", "advanced=true", "advanced=false"])
        files = self.git("ls-tree", "-r", "--name-only", "update-feed").splitlines()
        self.assertIn("metadata/2.snapshot.json", files)
        self.assertFalse([f for f in files if f.endswith((".key", ".exe", ".zip"))])

    def test_a_lost_race_is_repeated_on_top(self):
        self.run_script("feed.sh", "release")
        # Refuses the first push, as if somebody else had been faster.
        hook = self.remote / "hooks/pre-receive"
        hook.write_text('#!/bin/sh\n[ -e refused ] || { touch refused; exit 1; }\n')
        hook.chmod(0o755)
        self.set_version("1.3.0")
        self.assertIn("attempt 1", self.run_script("feed.sh", "release"))
        self.assertEqual(self.commits()[0], "chore(updates): offer v1.3.0")

    def test_missing_keys_change_nothing(self):
        del self.env["TUF_TARGETS_KEY"]
        self.assertIn("TUF_TARGETS_KEY", self.run_script("feed.sh", "release", ok=False))
        self.assertEqual(self.git("branch", "--list"), "")


if __name__ == "__main__":
    unittest.main()
