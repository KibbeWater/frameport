from __future__ import annotations

import os
import sys
from pathlib import Path

import pytest

from frameport import Client, FrameportError
from frameport._blake3 import hexdigest
from frameport._layout import endpoint


# From the reference implementation. Byte `i` of the input is `i % 251`.
@pytest.mark.parametrize(
    ("length", "digest"),
    [
        (0, "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262"),
        (1, "2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213"),
        (64, "4eed7141ea4a5cd4b788606bd23f46e212af9cacebacdc7d1f4c6dc7f2511b98"),
        (65, "de1e5fa0be70df6d2be8fffd0e99ceaa8eb6e8c93a63f2d8d1c30ecb6b263dee"),
        (1023, "10108970eeda3eb932baac1428c7a2163b0e924c9a9e25b35bba72b28f70bd11"),
        (1024, "42214739f095a406f3fc83deb889744ac00df831c10daa55189b5d121c855af7"),
        (1025, "d00278ae47eb27b34faecf67b4fe263f82d5412916c1ffd97c8cb7fb814b8444"),
        (2048, "e776b6028c7cd22a4d0ba182a8bf62205d2ef576467e838ed6f2529b85fba24a"),
        (2049, "5f4d72f40d7a5f82b15ca2b2e44b1de3c2ef86c426c95c1af0b6879522563030"),
        (3073, "7124b49501012f81cc7f11ca069ec9226cecb8a2c850cfe644e327d22d3e1cd3"),
        (5000, "ee78d92070de3df1c57c37002abf0a6b1a6589acdeef4d8ffac7cf3d9e8f2836"),
    ],
)
def test_blake3_matches_the_reference(length: int, digest: str) -> None:
    assert hexdigest(bytes(i % 251 for i in range(length))) == digest


def test_an_empty_home_is_refused(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setenv("FRAMEPORT_HOME", "")
    with pytest.raises(FrameportError) as caught:
        Client()
    assert caught.value.code == "INVALID_INPUT"


@pytest.mark.skipif(sys.platform == "win32", reason="Unix sockets")
def test_short_homes_hold_their_own_socket() -> None:
    home = Path("/").resolve()
    assert endpoint(str(home)) == "/run/service.sock"


@pytest.mark.skipif(sys.platform == "win32", reason="Unix sockets")
def test_long_homes_use_a_short_path_whatever_their_spelling(tmp_path: Path) -> None:
    real = tmp_path.resolve() / ("x" * 100)
    real.mkdir()
    link = tmp_path / "link"
    link.symlink_to(real)
    key = hexdigest(os.fsencode(real))[:32]
    expected = f"/tmp/frameport-{os.geteuid()}-{key}/service.sock"
    assert endpoint(str(real)) == expected
    assert endpoint(str(link)) == expected


@pytest.mark.skipif(sys.platform != "darwin", reason="Needs a case-insensitive disk")
def test_letter_case_does_not_change_the_endpoint(tmp_path: Path) -> None:
    real = tmp_path.resolve() / ("x" * 100)
    real.mkdir()
    other = real.with_name("X" * 100)
    if not other.exists():
        pytest.skip("This disk is case-sensitive.")
    assert endpoint(str(other)) == endpoint(str(real))


@pytest.mark.skipif(sys.platform != "win32", reason="Named pipes")
def test_the_pipe_name_covers_the_verbatim_path(tmp_path: Path) -> None:
    key = hexdigest(("\\\\?\\" + str(tmp_path.resolve())).encode())[:32]
    assert endpoint(str(tmp_path)) == f"\\\\.\\pipe\\frameport-{key}"
