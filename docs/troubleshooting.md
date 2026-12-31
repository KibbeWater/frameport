# Troubleshooting

Start with these three commands:

```sh
frameport status
frameport workers list
frameport jobs logs JOB_ID
```

`status` lists current problems. For machine-readable details, `frameport capabilities --json` shows `problems` for each renderer.

## A job does not start

| State or message | Cause | What helps |
| --- | --- | --- |
| `waiting_for_worker` | The worker is off, asleep or out of reach | Turn it on. The job starts by itself |
| `paused` | The queue is paused | `frameport queue resume` |
| `queued` for a long time | Another shot is rendering | Wait. A worker renders one shot at a time |
| `preparing` for a long time | The shot before it is rendering | Wait. Its files are on the worker already |
| `queued` with `"worker": "pool"` | Every worker is busy, or none has the renderer the shot needs | Wait, or check `frameport workers list` |

## The worker has no renderer

```text
NAME   CONNECTED  ACCEPTING  PLATFORM     FREE      RENDERERS
local  yes        yes        macos-arm64  69.0 GiB
```

The column `RENDERERS` is empty until you set one up. Use the [simulated renderer](simulated-worker.md) or set up [Flashback](quickstart.md#real-footage).

## Flashback is not available

`frameport capabilities --json` lists every reason. Frequent ones:

| Message | What helps |
| --- | --- |
| "The Frameport bridge mod is missing." | [Build it](../bridge/README.md) and put it next to the `frameport` program as `frameport-bridge.jar`. An installed Frameport brings it along, so reinstall that |
| "The bridge mod does not match this Frameport version." | The same. Build the program and the bridge from the same commit |
| "The source instance does not exist." | Correct `source_instance` in the `flashback` setting |
| "The source instance is not recognized." | Choose the instance folder of Prism Launcher, or the game folder of the official launcher |
| "… game libraries are missing." | Start the installation once in its launcher |
| "Java 25 was not found." | Start it once in its launcher, or set `java_executable` |
| "The source instance has a Flashback version that does not work here." | Install 0.43.6 to 0.50.0 |

## A submission is refused

| Code | What helps |
| --- | --- |
| `EXTERNAL_ID_CONFLICT` | The shot, an input or the profile changed since the first submission. Use a new `external_id` and filename |
| `DESTINATION_EXISTS` | Files with this name exist. Move them away or choose a new filename |
| `UNSAFE_PATH` | An input is outside the manifest's directory. Use an absolute path. Links count by their target |
| `INPUT_MISSING` | Paths start at the manifest, not at your current directory |

## A render fails

- `RENDER_FAILED` or `RENDERER_CRASHED`: read `frameport jobs logs JOB_ID`.
- `OUTPUT_INVALID`: the video differs from the request. `details` in the error says how.
- `AUTHORIZATION_REQUIRED`: [approve the content](pairing.md#approvals) on the worker, then retry the job.
- **The computer is short of memory while it renders.** A second game may be loading the next shot. `frameport settings set spare_game off` on the worker stops that. See [the next shot](cli.md#the-next-shot).
- **You want to watch the game.** On Windows it renders without a visible window. `frameport settings set hide_game_window false` on the worker shows it.
- `INSUFFICIENT_DISK`: check both computers. `frameport cache evict` frees space.

## Pairing fails

- **The code is wrong or expired.** Run `frameport devices pair --listen` again. Each code is valid for 2 minutes.
- **No connection.** Check that both computers are in the same network and that the firewall of the worker allows incoming UDP. Many guest networks separate their devices.
- **`devices discover` finds nothing.** Discovery may be off, or the network blocks mDNS. Use the address instead.
- **"Pair them again" directly after pairing.** `PEER_REVOKED` or `PERMISSION_DENIED` can appear for about a second after a new pairing. Wait and try again. A job that failed this way needs `frameport jobs retry JOB_ID`.

## A watch ends early

| Exit code | Meaning |
| --- | --- |
| 6 | Your `--timeout` was reached. The render continues |
| 11 | The cursor is too old, or the connection was lost. Watch again without `--after` |
| 12 | The service cannot be started |

None of these stops the render.

## The service does not start

Run it in the foreground to see its messages:

```sh
frameport service stop --now
frameport service run
```

The log is `logs/service.log` in the data directory. `FRAMEPORT_LOG=debug` adds detail.

The data directory is:

- macOS: `~/Library/Application Support/Frameport`
- Windows: `%LOCALAPPDATA%\Frameport\data`
- or the value of `FRAMEPORT_HOME`

`PROTOCOL_MISMATCH` can appear after an update or a new build, while the old service is still running. End it with `frameport service stop`.

## Report a bug

Open an issue with the output of `frameport support preview`. Read it first. Report security problems [in private](../SECURITY.md).
