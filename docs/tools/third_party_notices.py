#!/usr/bin/env python3
"""Writes THIRD_PARTY_NOTICES.md from the locked dependency tree.

Needs only Python 3.10 and Cargo. Run it after every change to Cargo.lock:

    python3 docs/tools/third_party_notices.py          write the file
    python3 docs/tools/third_party_notices.py --check  fail if it is out of date
"""

import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
OUTPUT = ROOT / "THIRD_PARTY_NOTICES.md"
PROGRAMS = ("frameport-cli", "frameport-desktop")
TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
)
# Used without a remark. The first one that a package offers applies.
PLAIN = (
    "MIT",
    "Apache-2.0",
    "ISC",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "Zlib",
    "Unicode-3.0",
    "0BSD",
    "MIT-0",
    "BSL-1.0",
    "CC0-1.0",
    "Unlicense",
)
FILE_NAME = re.compile(r"(?i)^(licen[cs]e|copying|notice|copyright|unlicense)")
EMAIL = re.compile(r"([A-Za-z0-9][\w.%+-]*)@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})")
# Sources of other projects inside a crate, which the crate's own files do not cover.
NESTED = {"openh264-sys2": ["upstream/LICENSE"]}

HEADER = """\
# Third-party notices

Frameport is licensed under the [MIT License](LICENSE). Its programs contain the packages below, each under its own licence.

This file is generated from `Cargo.lock` by `docs/tools/third_party_notices.py`. Do not edit it by hand. It covers what is linked into `frameport` and `frameport-desktop` on macOS and Windows. Tools that only run during a build are left out.

In the licence texts, `@` in e-mail addresses is written as ` at `. Nothing else is changed, apart from white space at the ends of lines.
"""

FOOTER = """\
## Other parts

- **Rust standard library**: MIT OR Apache-2.0, by the Rust project.
- **Bridge mod**: holds only its own classes. It is compiled against Minecraft, Fabric Loader and Flashback, and none of them is part of it or of this repository. Flashback's licence reserves all rights.
- **H.264**: `openh264-sys2` compiles Cisco's OpenH264 from source. Frameport uses only the decoder, to check videos. H.264 is covered by patents in some countries. Cisco's patent arrangement is for the binaries that Cisco itself distributes, and these are not used.
- **Gradle wrapper** (`bridge/gradle/wrapper/gradle-wrapper.jar`): Apache-2.0, by the Gradle project. It is in the repository and not in any program.
- **Python client**: has no dependencies.
"""


def cargo(*arguments: str) -> str:
    command = ["cargo", *arguments]
    return subprocess.run(command, cwd=ROOT, check=True, stdout=subprocess.PIPE, text=True).stdout


def linked() -> set[tuple[str, str]]:
    found = set()
    packages = [part for name in PROGRAMS for part in ("--package", name)]
    for target in TARGETS:
        tree = cargo(
            "tree", "--locked", *packages, "--target", target,
            "--edges", "normal,no-proc-macro", "--prefix", "none", "--format", "{p}",
        )  # fmt: skip
        for line in filter(None, map(str.strip, tree.splitlines())):
            name, version = line.split()[:2]
            found.add((name, version.removeprefix("v")))
    return found


def alternatives(expression: str) -> list[str]:
    """The licences to choose from. Empty if more than one applies at once."""
    text = expression.replace("/", " OR ")
    if " AND " in text or "(" in text:
        return []
    return [part.strip() for part in text.split(" OR ")]


def applied(expression: str) -> str:
    choices = alternatives(expression)
    return next((name for name in PLAIN if name in choices), expression)


def remarkable(expression: str) -> bool:
    choices = alternatives(expression)
    if choices:
        return not any(name in PLAIN for name in choices)
    words = re.split(r"[\s()/]+", expression)
    return any(w and w not in ("AND", "OR") and w not in PLAIN for w in words)


def clean(text: str) -> str:
    text = EMAIL.sub(r"\1 at \2", text.replace("\r\n", "\n").replace("\f", ""))
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n")


def licence_files(package: dict, licence: str) -> list[tuple[str, str]]:
    folder = Path(package["manifest_path"]).parent
    paths = [p for p in sorted(folder.iterdir()) if p.is_file() and FILE_NAME.match(p.name)]
    wanted = {"MIT": "mit", "Apache-2.0": "apache", "Unlicense": "unlicense"}.get(licence)
    if len(paths) > 1 and wanted:
        # Other licences on offer do not apply. Notices always do.
        exact = [p for p in paths if wanted in p.name.lower()]
        shared = [p for p in paths if re.match(r"(?i)^(notice|copyright)", p.name)]
        if exact:
            paths = exact + [p for p in shared if p not in exact]
    paths += [folder / name for name in NESTED.get(package["name"], [])]
    texts = [(p.name, clean(p.read_text("utf-8", errors="replace"))) for p in paths]
    return [(name, text) for name, text in texts if text]


def anchor(number: int) -> str:
    return f"text-{number}"


def generate() -> str:
    names = linked()
    metadata = json.loads(cargo("metadata", "--locked", "--format-version", "1"))
    packages = [
        p for p in metadata["packages"] if p["source"] and (p["name"], p["version"]) in names
    ]
    packages.sort(key=lambda p: (p["name"], p["version"]))

    numbers: dict[str, int] = {}
    users = defaultdict(list)
    rows, special, silent = [], [], []
    for p in packages:
        label = f"{p['name']} {p['version']}"
        expression = p["license"] or "not stated"
        licence = applied(expression)
        if remarkable(expression):
            special.append(f"- `{label}`: {expression}. Source: <{p['repository'] or p['homepage']}>")
        files = licence_files(p, licence)
        if not files:
            by = ", ".join(re.sub(r"\s*<[^>]*>", "", a) for a in p["authors"]) or "its contributors"
            silent.append(f"- `{label}`: {licence}, by {clean(by)}. Source: <{p['repository']}>")
        links = []
        for _, text in files:
            number = numbers.setdefault(text, len(numbers) + 1)
            if label not in users[number]:
                users[number].append(label)
                links.append(f"[{number}](#{anchor(number)})")
        rows.append(f"| {p['name']} | {p['version']} | {expression} | {', '.join(links) or 'none'} |")

    out = [HEADER]
    if special:
        out += [
            "## Licences with extra conditions\n",
            "These packages are used unmodified. Their source is available at the address given.\n",
            "\n".join(special) + "\n",
        ]
    out += [
        "## Packages\n",
        "Where a package offers a choice, Frameport uses it under the first of these that it offers: "
        + ", ".join(PLAIN)
        + ".\n",
        "| Package | Version | Licence | Text |\n| --- | --- | --- | --- |\n" + "\n".join(rows) + "\n",
        "## Packages without a licence file\n",
        "These state a licence but ship no text. The standard text of that licence applies.\n",
        "\n".join(silent) + "\n",
        FOOTER,
        "## Licence texts\n",
    ]
    for text, number in numbers.items():
        fence = "`" * max(3, *(len(run) + 1 for run in re.findall(r"`+", text)), 3)
        out += [
            f'<a id="{anchor(number)}"></a>\n\n### Text {number}\n',
            f"Used by {', '.join(users[number])}.\n",
            f"{fence}text\n{text}\n{fence}\n",
        ]
    return "\n".join(out).rstrip("\n") + "\n"


def main() -> int:
    text = generate()
    if "--check" in sys.argv[1:]:
        current = OUTPUT.read_text("utf-8") if OUTPUT.exists() else ""
        if current != text:
            print(f"{OUTPUT.name} is out of date. Run python3 docs/tools/third_party_notices.py")
            return 1
        return 0
    OUTPUT.write_text(text, "utf-8", newline="\n")
    print(f"wrote {OUTPUT.name}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
