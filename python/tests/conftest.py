from __future__ import annotations

import sys
import tempfile
from collections.abc import Iterator
from pathlib import Path

import pytest

from frameport import Client, _client

if sys.platform == "win32":
    collect_ignore = ["test_calls.py", "test_watch.py", "test_examples.py"]
else:
    from fake_service import FakeService

    @pytest.fixture
    def service(monkeypatch: pytest.MonkeyPatch) -> Iterator[FakeService]:
        monkeypatch.setattr(_client, "_FIRST_DELAY", 0.01)
        # The default temporary directory is too long for a socket path.
        with tempfile.TemporaryDirectory(prefix="fp-", dir="/tmp") as home:
            monkeypatch.setenv("FRAMEPORT_HOME", home)
            service = FakeService(Path(home))
            yield service
            service.stop()

    @pytest.fixture
    def client(service: FakeService) -> Iterator[Client]:
        client = Client(timeout=10)
        yield client
        client.close()
