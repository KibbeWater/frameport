"""Finds the local API endpoint. Must match ``crates/ipc/src/layout.rs``."""

from __future__ import annotations

import os
import sys
from pathlib import Path

from ._blake3 import hexdigest
from ._types import FrameportError

HOME_ENV = "FRAMEPORT_HOME"


def resolve_home() -> str:
    """The data directory from ``FRAMEPORT_HOME``, or the platform default."""
    home = os.environ.get(HOME_ENV)
    if home is None:
        return _default_home()
    if not home:
        # Falling back here could point a test at the user's real data.
        raise FrameportError.new(
            "INVALID_INPUT",
            "request",
            "FRAMEPORT_HOME is empty. Set it to a directory or unset it.",
        )
    return home


if sys.platform == "win32":

    def _default_home() -> str:
        import ctypes
        import uuid

        local_app_data = uuid.UUID("F1B32785-6FBA-4FCF-9D55-7B8E7F157091").bytes_le
        found = ctypes.c_wchar_p()
        status = ctypes.windll.shell32.SHGetKnownFolderPath(
            local_app_data, 0, None, ctypes.byref(found)
        )
        try:
            if status != 0 or not found.value:
                raise _no_home()
            return str(Path(found.value, "Frameport", "data"))
        finally:
            ctypes.windll.ole32.CoTaskMemFree(found)

    def endpoint(home: str) -> str:
        """The pipe name. Ask again for each connection, because it can change
        when the directory is created."""
        try:
            path = os.path.realpath(home, strict=True)
        except OSError:
            path = os.path.abspath(home)
        else:
            # The service hashes the verbatim form that Windows reports, and
            # `realpath` strips its prefix.
            if not path.startswith("\\\\?\\"):
                path = f"\\\\?\\UNC\\{path[2:]}" if path.startswith("\\\\") else f"\\\\?\\{path}"
        key = hexdigest(path.encode("utf-8", "surrogatepass"))[:32]
        return f"\\\\.\\pipe\\frameport-{key}"

else:
    # `sun_path` holds 104 bytes on macOS, including the terminator.
    _MAX_SOCKET_PATH = 103

    def _default_home() -> str:
        try:
            user = Path.home()
        except RuntimeError:
            raise _no_home() from None
        if sys.platform == "darwin":
            return str(user / "Library/Application Support/Frameport")
        data = os.environ.get("XDG_DATA_HOME", "")
        return str(
            (Path(data) if Path(data).is_absolute() else user / ".local/share") / "frameport"
        )

    def _canonical(home: str) -> bytes:
        """The C library's ``realpath``, which is what the service calls. On
        macOS it also corrects letter case, unlike ``os.path.realpath``."""
        import ctypes

        libc = ctypes.CDLL(None)
        libc.realpath.argtypes = [ctypes.c_char_p, ctypes.c_char_p]
        libc.realpath.restype = ctypes.c_void_p
        resolved = ctypes.create_string_buffer(4097)
        path = os.fsencode(os.path.abspath(home) if not home.startswith("/") else home)
        return resolved.value if libc.realpath(path, resolved) else path

    def endpoint(home: str) -> str:
        """The socket path. Ask again for each connection, because it can change
        when the directory is created."""
        path = _canonical(home)
        socket = path.rstrip(b"/") + b"/run/service.sock"
        if len(socket) > _MAX_SOCKET_PATH:
            # Independent of TMPDIR, which can differ from the service's.
            key = hexdigest(path)[:32]
            socket = f"/tmp/frameport-{os.geteuid()}-{key}/service.sock".encode()
        return os.fsdecode(socket)


def _no_home() -> FrameportError:
    return FrameportError.new(
        "INVALID_INPUT",
        "request",
        "No home directory was found for this user. Set FRAMEPORT_HOME.",
    )
