# Architecture

Frameport runs one background service per signed-in user. The CLI, desktop app, Python client and MCP server are clients of that service. They all speak the same local API.

```text
frameport CLI ─┐
desktop + tray ┼─ local API (ipc) ─ service ─┬─ worker runtime (this machine)
Python, MCP ───┘                 (controller) └─ QUIC (net) ─ worker runtime (peer)
```

## Crates

| Crate | Owns |
| --- | --- |
| `core` | Data types, pure validation and the traits below. No I/O |
| `store` | SQLite state, the event journal and the content-addressed object store |
| `media` | Checks finished videos against the request |
| `render` | The simulated renderer and the Flashback adapter |
| `profiles` | Profile resolution, imports, shader options, difference reports and activation |
| `net` | Device identity, discovery, pairing and the QUIC transport |
| `ipc` | Data directory layout, local API framing, client and server transport |
| `worker` | Runs offers from a controller: permissions, staging, rendering, result retention |
| `service` | The controller: submission, scheduling, delivery, watch streams and API methods |
| `update` | Signed update metadata, download, verification and staged installation |
| `cli` | The `frameport` binary, agent skill installer and MCP server |

`apps/desktop` is the GPUI app. `bridge` is the Fabric mod that drives Flashback in the game.

The [optional coordinator](coordinator.md) introduces enrolled devices across networks. Peer QUIC still carries every job and file.

## Rules that hold everywhere

- **One seam for workers.** The scheduler talks to `core::traits::WorkerEndpoint`. The worker runtime implements it directly. `net` implements it over QUIC. Local and remote jobs follow the same path.
- **Journal first.** A state change and its event commit in one SQLite transaction before anyone is told. A worker journals acceptance before it replies.
- **Terminal means usable.** The service emits `job.completed` only after the report, log, extra files and video are verified and published in the destination directory, in that order.
- **Unknown is not failed.** After a transport error the controller asks the assigned worker about the attempt. It never starts a second export on its own.
- **An export has one owner.** The controller acknowledges an export only after it was delivered, found unusable by its own check, or given up by the user. Until then the worker keeps it, for up to 7 days after a failed delivery.
- **No overwrites.** Publication uses a create-new operation. An existing destination is an error unless the recorded digest matches.
- **Paths stay local.** Peers exchange digests and logical names. Received names pass `core::paths` before use.
- **Errors are data.** Every failure is a `core::Error` with a stable code, stage and retry flag. Messages contain no absolute paths.

## Data directory

`FRAMEPORT_HOME` overrides the platform default. Tests always set it.

```text
state.sqlite      jobs, events, profiles, peers, approvals
objects/          immutable files by BLAKE3 digest
staging/          partial transfers
instances/        isolated game directories by revision
instances-spare/  the same for the game that loads the next shot
jobs/             one private directory per attempt
run/              service lock and local socket
logs/
```
