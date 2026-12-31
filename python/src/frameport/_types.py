"""Data types of the local API. Fields match the JSON one to one, except where
noted. Fields added by a newer service are ignored."""

from __future__ import annotations

import dataclasses
import functools
import types
import typing
from dataclasses import dataclass, field
from typing import Any, Literal, NewType, TypeAlias, TypedDict, TypeVar, cast

T = TypeVar("T")

ErrorCode: TypeAlias = Literal[
    "INVALID_MANIFEST",
    "INVALID_INPUT",
    "INPUT_MISSING",
    "UNSUPPORTED_VERSION",
    "UNSUPPORTED_SETTING",
    "UNSUPPORTED_EXTENSION",
    "UNSAFE_PATH",
    "LIMIT_EXCEEDED",
    "NOT_FOUND",
    "EXTERNAL_ID_CONFLICT",
    "INVALID_STATE",
    "AUTHORIZATION_REQUIRED",
    "PERMISSION_DENIED",
    "PEER_REVOKED",
    "PAIRING_FAILED",
    "WORKER_UNAVAILABLE",
    "OUTCOME_UNKNOWN",
    "PROTOCOL_MISMATCH",
    "PROFILE_MISMATCH",
    "DEPENDENCY_MISSING",
    "INSUFFICIENT_DISK",
    "ACTIVATION_FAILED",
    "RENDERER_UNAVAILABLE",
    "RENDER_FAILED",
    "RENDERER_CRASHED",
    "OUTPUT_INVALID",
    "TRANSFER_INTERRUPTED",
    "DIGEST_MISMATCH",
    "DESTINATION_EXISTS",
    "DELIVERY_FAILED",
    "CANCELLED",
    "TIMEOUT",
    "CURSOR_EXPIRED",
    "STREAM_ERROR",
    "SERVICE_UNAVAILABLE",
    "UPDATE_REJECTED",
    "INTERNAL",
]
"""A newer service can send codes that are not listed here."""

Stage: TypeAlias = Literal[
    "request",
    "preflight",
    "queue",
    "transfer",
    "prepare",
    "render",
    "validate",
    "return",
    "publish",
    "stream",
]

JobState: TypeAlias = Literal[
    "queued",
    "waiting_for_worker",
    "paused",
    "transferring",
    "preparing",
    "rendering",
    "validating",
    "returning",
    "cancelling",
    "completed",
    "failed",
    "cancelled",
]

OverallState: TypeAlias = Literal["offline", "ready", "active", "paused", "attention"]

WorkerTarget = NewType("WorkerTarget", str)
"""``local``, a peer ID, or ``pool`` while a pool job waits for any free worker.
``local`` and a peer ID can be passed as ``worker``, and ``any`` for the pool."""


@dataclass(frozen=True, kw_only=True)
class ErrorInfo:
    """Why something failed. Also found on failed jobs and in reports."""

    code: ErrorCode
    stage: Stage
    message: str
    """Says what to do. Contains no absolute paths."""
    retryable: bool
    required: str | None = None
    available: str | None = None
    details: Any = None


class FrameportError(Exception):
    """A request, connection or watch failed."""

    def __init__(self, info: ErrorInfo) -> None:
        super().__init__(info)
        self.info = info

    @classmethod
    def new(
        cls,
        code: ErrorCode,
        stage: Stage,
        message: str,
        *,
        retryable: bool = False,
        details: Any = None,
    ) -> FrameportError:
        return cls(
            ErrorInfo(code=code, stage=stage, message=message, retryable=retryable, details=details)
        )

    def __str__(self) -> str:
        return f"{self.info.message} [{self.info.code}, {self.info.stage}]"

    @property
    def code(self) -> ErrorCode:
        return self.info.code

    @property
    def stage(self) -> Stage:
        return self.info.stage

    @property
    def retryable(self) -> bool:
        return self.info.retryable


@dataclass(frozen=True, kw_only=True)
class Roles:
    controller: bool
    worker: bool


@dataclass(frozen=True, kw_only=True)
class Status:
    app_version: str
    api_version: int
    state: OverallState
    roles: Roles
    queue_paused: bool
    queued: int
    active: list[str]
    hosted: int = 0
    """Unfinished work for other computers."""
    pending_approvals: int
    cursor: str
    problems: list[ErrorInfo]


@dataclass(frozen=True, kw_only=True)
class RendererInfo:
    id: str
    version: str
    available: bool
    problems: list[ErrorInfo]
    encoders: list[str]
    extensions: dict[str, int]
    """Extension name to newest supported version."""
    max_width: int
    max_height: int
    reports_frames: bool


@dataclass(frozen=True, kw_only=True)
class WorkerInfo:
    app_version: str
    protocol_min: int
    protocol_max: int
    platform: str
    renderers: list[RendererInfo]
    free_bytes: int
    accepting_jobs: bool
    unavailable_reason: str | None = None
    permissions: dict[str, str]


@dataclass(frozen=True, kw_only=True)
class WorkerEntry:
    target: WorkerTarget
    name: str
    """Can be passed as ``worker``."""
    connected: bool
    info: WorkerInfo | None = None
    """Last known when disconnected."""


@dataclass(frozen=True, kw_only=True)
class Capabilities:
    app_version: str
    api_version: int
    manifest_versions: list[int]
    event_version: int
    workers: list[WorkerEntry]
    profiles: list[str]


@dataclass(frozen=True, kw_only=True)
class ValidationReport:
    valid: bool
    errors: list[ErrorInfo]
    warnings: list[str]
    unverified: list[str]
    """Checks that could not run, for example because the worker is offline."""
    transfer_bytes: int | None = None
    expected_frames: int | None = None


@dataclass(frozen=True, kw_only=True)
class Progress:
    """Unknown values are ``None``. Nothing here is estimated."""

    bytes_sent: int = 0
    bytes_to_send: int = 0
    bytes_received: int = 0
    bytes_to_receive: int = 0
    frames_done: int | None = None
    frames_total: int | None = None
    render_fps: float | None = None
    eta_seconds: float | None = None


@dataclass(frozen=True, kw_only=True)
class Artifacts:
    """Paths of verified files, spelled like the ``output_dir`` of the submission."""

    video: str
    report: str
    log: str | None = None
    files: list[str] = field(default_factory=list)
    """What the shot delivers besides its video."""


@dataclass(frozen=True, kw_only=True)
class Job:
    id: str
    external_id: str
    project: str
    batch_id: str | None = None
    batch_index: int = 0
    state: JobState
    attempt: int
    input_digest: str
    profile_revision: str
    worker: WorkerTarget
    """The worker of the current attempt."""
    pool: bool = False
    """Any free worker may take it. Each new attempt goes back to the pool."""
    worker_connected: bool
    created_at: str
    updated_at: str
    started_at: str | None = None
    finished_at: str | None = None
    progress: Progress
    error: ErrorInfo | None = None
    artifacts: Artifacts | None = None
    """Set once the job is completed."""
    cursor: str

    @property
    def is_finished(self) -> bool:
        return self.state in ("completed", "failed", "cancelled")


@dataclass(frozen=True, kw_only=True)
class Submitted:
    batch_id: str | None = None
    jobs: list[Job]
    """In manifest order."""
    existing: bool
    """An identical earlier submission was returned."""
    warnings: list[str]
    cursor: str
    """Watch after this to see everything since the submission."""


@dataclass(frozen=True, kw_only=True)
class AttemptLog:
    attempt: int
    text: str
    truncated: bool


@dataclass(frozen=True, kw_only=True)
class BatchSummary:
    """Job IDs by outcome."""

    total: int
    completed: list[str]
    failed: list[str]
    cancelled: list[str]


@dataclass(frozen=True, kw_only=True)
class Snapshot:
    """The state of every watched job. Replaces everything known so far."""

    cursor: str
    jobs: list[Job]


@dataclass(frozen=True, kw_only=True)
class Event:
    """One change. ``cursor`` identifies it and is where a watch can resume."""

    schema_version: int
    cursor: str
    at: str


@dataclass(frozen=True, kw_only=True)
class JobEvent(Event):
    batch_id: str | None = None
    job_id: str
    attempt: int


@dataclass(frozen=True, kw_only=True)
class JobStateChanged(JobEvent):
    state: JobState


@dataclass(frozen=True, kw_only=True)
class JobProgress(JobEvent):
    """Not stored, so ``cursor`` belongs to an earlier event that may not have
    arrived yet. Do not save it as a checkpoint."""

    state: JobState
    progress: Progress


@dataclass(frozen=True, kw_only=True)
class JobCompleted(JobEvent):
    """The files are verified and in place."""

    artifacts: Artifacts


@dataclass(frozen=True, kw_only=True)
class JobFailed(JobEvent):
    error: ErrorInfo


@dataclass(frozen=True, kw_only=True)
class JobCancelled(JobEvent):
    error: ErrorInfo


@dataclass(frozen=True, kw_only=True)
class JobAssigned(JobEvent):
    """A worker took a pool job for this attempt."""

    worker: WorkerTarget


@dataclass(frozen=True, kw_only=True)
class BatchFinished(Event):
    """Every member is finished. Repeats if a retried member finishes again."""

    batch_id: str
    summary: BatchSummary


@dataclass(frozen=True, kw_only=True)
class QueueChanged(Event):
    paused: bool


@dataclass(frozen=True, kw_only=True)
class HostedChanged(Event):
    hosted: int


@dataclass(frozen=True, kw_only=True)
class WorkerConnection(Event):
    peer_id: str
    connected: bool


@dataclass(frozen=True, kw_only=True)
class DevicePaired(Event):
    """Repeats if a known device is paired again."""

    peer_id: str
    name: str


@dataclass(frozen=True, kw_only=True)
class DeviceJoined(Event):
    """Another member of the network told this device about a new one."""

    peer_id: str
    name: str
    introduced_by: str


@dataclass(frozen=True, kw_only=True)
class DeviceRemoved(Event):
    """The device was removed from the network, here or on another member."""

    peer_id: str


@dataclass(frozen=True, kw_only=True)
class ApprovalRequested(Event):
    approval_id: str
    label: str


@dataclass(frozen=True, kw_only=True)
class ApprovalDecided(Event):
    approval_id: str
    granted: bool


@dataclass(frozen=True, kw_only=True)
class UnknownEvent(Event):
    """An event type added after this client was released."""

    type: str
    data: dict[str, Any]
    """The whole event as received."""


_EVENTS: dict[str, type[Event]] = {
    "job.state": JobStateChanged,
    "job.progress": JobProgress,
    "job.completed": JobCompleted,
    "job.failed": JobFailed,
    "job.cancelled": JobCancelled,
    "job.assigned": JobAssigned,
    "batch.finished": BatchFinished,
    "queue.changed": QueueChanged,
    "hosted.changed": HostedChanged,
    "worker.connection": WorkerConnection,
    "device.paired": DevicePaired,
    "device.joined": DeviceJoined,
    "device.removed": DeviceRemoved,
    "approval.requested": ApprovalRequested,
    "approval.decided": ApprovalDecided,
}


class Inputs(TypedDict):
    """Paths relative to the manifest's directory."""

    replay: str
    editor_state: str


class CameraPose(TypedDict):
    x: float
    y: float
    z: float
    yaw: float
    pitch: float


class _RequiredSettings(TypedDict):
    width: int
    height: int
    fps: float
    start_tick: int
    end_tick: int


class ShotSettings(_RequiredSettings, total=False):
    audio: bool
    bitrate: int
    codec: Literal["h264", "h265", "av1", "prores"]
    encoder: str
    initial_camera: CameraPose
    supersampling: bool
    warmup_frames: int
    # Not `pass`, which is a keyword. Use a plain dictionary for that setting.
    depth_range: float
    transparent: bool
    camera_track: bool


class OutputSpec(TypedDict):
    filename: str
    format: Literal["mp4", "mov"]


class _RequiredExtension(TypedDict):
    version: int


class Extension(_RequiredExtension, total=False):
    required: bool
    data: Any
    assets: dict[str, str]


class _RequiredShot(TypedDict):
    schema_version: Literal[1]
    external_id: str
    renderer: str
    profile: str
    inputs: Inputs
    settings: ShotSettings
    output: OutputSpec


class ShotManifest(_RequiredShot, total=False):
    extensions: dict[str, Extension]


class BatchManifest(TypedDict):
    schema_version: Literal[1]
    external_id: str
    shots: list[ShotManifest]


def unreadable() -> FrameportError:
    return FrameportError.new(
        "PROTOCOL_MISMATCH",
        "request",
        "The service sent a response this client cannot read. Use matching Frameport versions.",
    )


def decode(kind: type[T], value: object) -> T:
    """Builds ``kind`` from parsed JSON, or raises ``PROTOCOL_MISMATCH``."""
    try:
        return cast(T, _build(kind, value))
    except (TypeError, KeyError):
        raise unreadable() from None


def decode_event(value: object) -> Event:
    if not isinstance(value, dict) or not isinstance(value.get("type"), str):
        raise unreadable()
    known = _EVENTS.get(value["type"])
    if known is None:
        return decode(UnknownEvent, {**value, "data": value})
    return decode(known, value)


@functools.cache
def _fields(kind: Any) -> list[tuple[str, Any, bool]]:
    hints = typing.get_type_hints(kind)
    return [
        (
            f.name,
            hints[f.name],
            f.default is dataclasses.MISSING and f.default_factory is dataclasses.MISSING,
        )
        for f in dataclasses.fields(kind)
    ]


def _build(kind: Any, value: Any) -> Any:
    if kind is Any:
        return value
    if kind is WorkerTarget:
        return value if value in ("local", "pool") else _build(str, value["peer"])
    if dataclasses.is_dataclass(kind):
        _expect(dict, value)
        return cast(Any, kind)(
            **{
                name: _build(hint, value[name])
                for name, hint, required in _fields(cast(Any, kind))
                if required or name in value
            }
        )
    origin, args = typing.get_origin(kind), typing.get_args(kind)
    if origin is types.UnionType:
        return None if value is None else _build(args[0], value)
    if origin is list:
        return [_build(args[0], item) for item in _expect(list, value)]
    if origin is dict:
        return {key: _build(args[1], item) for key, item in _expect(dict, value).items()}
    if origin is Literal:
        # Unlisted values pass through: a newer service may add some.
        return _expect(str, value)
    if kind is float and type(value) is int:
        return float(value)
    return _expect(kind, value)


def _expect(kind: type[T], value: Any) -> T:
    # Exact, because `bool` is a subclass of `int`.
    if type(value) is not kind:
        raise TypeError
    return value
