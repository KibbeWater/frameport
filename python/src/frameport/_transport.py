"""Byte streams to the service: a Unix socket or a Windows named pipe.

Both offer the same methods. One thread uses a stream. Only ``abort`` may be
called from another one, and it makes a blocked ``read`` return.
"""

from __future__ import annotations

import sys

_READ_SIZE = 64 * 1024
_CONNECT_TIMEOUT = 10.0
_WRITE_TIMEOUT = 30.0

if sys.platform == "win32":
    import _winapi
    import ctypes
    import time
    from ctypes import wintypes

    _SECURITY_IDENTIFICATION = 0x0001_0000
    _SECURITY_SQOS_PRESENT = 0x0010_0000
    _TOKEN_QUERY = 0x0008
    _TOKEN_USER = 1
    _SE_KERNEL_OBJECT = 6
    _OWNER_SECURITY_INFORMATION = 1

    class Stream:
        def __init__(self, endpoint: str) -> None:
            self._aborted = False
            self._pending: _winapi.Overlapped | None = None
            deadline = time.monotonic() + _CONNECT_TIMEOUT
            while True:
                try:
                    self._handle = _winapi.CreateFile(
                        endpoint,
                        _winapi.GENERIC_READ | _winapi.GENERIC_WRITE,
                        0,
                        _winapi.NULL,
                        _winapi.OPEN_EXISTING,
                        # The service may learn who the user is, not act as them.
                        _winapi.FILE_FLAG_OVERLAPPED
                        | _SECURITY_SQOS_PRESENT
                        | _SECURITY_IDENTIFICATION,
                        _winapi.NULL,
                    )
                    break
                except OSError as e:
                    # Every instance is taken until the server creates the next one.
                    if e.winerror != _winapi.ERROR_PIPE_BUSY or time.monotonic() > deadline:
                        raise
                    time.sleep(0.02)
            try:
                if not _owned_by_current_user(self._handle):
                    raise PermissionError
            except BaseException:
                self.close()
                raise

        def read(self, timeout: float | None) -> bytes:
            """Empty at the end of the stream. ``TimeoutError`` if nothing arrives."""
            try:
                operation, _ = _winapi.ReadFile(self._handle, _READ_SIZE, overlapped=True)
                count = self._finish(operation, timeout)
            except BrokenPipeError:
                return b""
            return bytes(operation.getbuffer() or b"")[:count]

        def write(self, data: bytes) -> None:
            while data:
                operation, _ = _winapi.WriteFile(self._handle, data, overlapped=True)
                data = data[self._finish(operation, _WRITE_TIMEOUT) :]

        def _finish(self, operation: _winapi.Overlapped, timeout: float | None) -> int:
            """Waits for the operation and returns the number of bytes moved."""
            self._pending = operation
            timed_out = False
            try:
                if self._aborted:
                    operation.cancel()
                limit = _winapi.INFINITE if timeout is None else max(0, round(timeout * 1000))
                waited = _winapi.WaitForMultipleObjects([operation.event], False, limit)
                timed_out = waited == _winapi.WAIT_TIMEOUT
            finally:
                # The buffer must stay alive until the system is done with it.
                # Cancelling an operation that has completed does nothing.
                self._pending = None
                operation.cancel()
                count, error = operation.GetOverlappedResult(True)
            if error == _winapi.ERROR_OPERATION_ABORTED:
                if timed_out:
                    raise TimeoutError
                raise BrokenPipeError
            return count

        def abort(self) -> None:
            self._aborted = True
            pending = self._pending
            if pending is not None:
                pending.cancel()

        def close(self) -> None:
            _winapi.CloseHandle(self._handle)

    def _owned_by_current_user(pipe: int) -> bool:
        """Stops another account that claimed the name first from posing as the
        service."""
        kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)
        advapi32 = ctypes.WinDLL("advapi32", use_last_error=True)
        kernel32.GetCurrentProcess.restype = wintypes.HANDLE
        kernel32.LocalFree.argtypes = [ctypes.c_void_p]
        advapi32.OpenProcessToken.argtypes = [
            wintypes.HANDLE,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.HANDLE),
        ]
        advapi32.GetTokenInformation.argtypes = [
            wintypes.HANDLE,
            ctypes.c_int,
            ctypes.c_void_p,
            wintypes.DWORD,
            ctypes.POINTER(wintypes.DWORD),
        ]
        advapi32.GetSecurityInfo.argtypes = [
            wintypes.HANDLE,
            ctypes.c_int,
            wintypes.DWORD,
            *[ctypes.c_void_p] * 5,
        ]
        advapi32.GetSecurityInfo.restype = wintypes.DWORD
        advapi32.EqualSid.argtypes = [ctypes.c_void_p, ctypes.c_void_p]

        token = wintypes.HANDLE()
        if not advapi32.OpenProcessToken(
            kernel32.GetCurrentProcess(), _TOKEN_QUERY, ctypes.byref(token)
        ):
            raise ctypes.WinError(ctypes.get_last_error())
        try:
            size = wintypes.DWORD()
            advapi32.GetTokenInformation(token, _TOKEN_USER, None, 0, ctypes.byref(size))
            # Pointer elements give TOKEN_USER the alignment it needs. Its first
            # member is a pointer to the SID, which follows in the same buffer.
            pointer_size = ctypes.sizeof(ctypes.c_void_p)
            user = (ctypes.c_void_p * (size.value // pointer_size + 1))()
            if not advapi32.GetTokenInformation(
                token, _TOKEN_USER, user, ctypes.sizeof(user), ctypes.byref(size)
            ):
                raise ctypes.WinError(ctypes.get_last_error())
        finally:
            _winapi.CloseHandle(token.value or 0)

        owner, descriptor = ctypes.c_void_p(), ctypes.c_void_p()
        status = advapi32.GetSecurityInfo(
            pipe,
            _SE_KERNEL_OBJECT,
            _OWNER_SECURITY_INFORMATION,
            ctypes.byref(owner),
            None,
            None,
            None,
            ctypes.byref(descriptor),
        )
        if status != 0:
            raise ctypes.WinError(status)
        try:
            return bool(owner.value and advapi32.EqualSid(owner, user[0]))
        finally:
            kernel32.LocalFree(descriptor)

else:
    import contextlib
    import os
    import socket
    import struct

    class Stream:
        def __init__(self, endpoint: str) -> None:
            self._socket = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            try:
                self._socket.settimeout(_CONNECT_TIMEOUT)
                self._socket.connect(endpoint)
                if _peer_user(self._socket) != os.geteuid():
                    raise PermissionError
            except BaseException:
                self._socket.close()
                raise

        def read(self, timeout: float | None) -> bytes:
            """Empty at the end of the stream. ``TimeoutError`` if nothing arrives."""
            # Zero would mean non-blocking, which fails with a different error.
            self._socket.settimeout(None if timeout is None else max(timeout, 0.001))
            return self._socket.recv(_READ_SIZE)

        def write(self, data: bytes) -> None:
            self._socket.settimeout(_WRITE_TIMEOUT)
            self._socket.sendall(data)

        def abort(self) -> None:
            # Fails if it is already disconnected.
            with contextlib.suppress(OSError):
                self._socket.shutdown(socket.SHUT_RDWR)

        def close(self) -> None:
            self._socket.close()

    def _peer_user(connection: socket.socket) -> int:
        """The user that owns the service, as the system reports it."""
        if sys.platform == "darwin":
            # struct xucred: version, uid, group count and 16 groups.
            local_peercred = 1
            credentials = connection.getsockopt(0, local_peercred, 76)
            return int(struct.unpack_from("=II", credentials)[1])
        # struct ucred: pid, uid, gid.
        credentials = connection.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
        return int(struct.unpack("=iII", credentials)[1])
