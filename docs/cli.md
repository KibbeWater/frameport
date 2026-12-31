# Command line

This page shows how the commands fit together. [The command reference](command-reference.md) lists each command, flag and exit code. It is generated from the program. `frameport describe` prints the same information as JSON, and `frameport COMMAND --help` prints it as text.

## Rules for all commands

- Commands that need the service start it if it is not running.
- `--json` prints exactly one JSON value on stdout. Text for people goes to stderr.
- `watch` has `--jsonl` instead. It prints one JSON object per line.
- A failure with `--json` is `{"error": …}`. The [error codes and exit codes](jobs.md#errors) are stable.
- Ending a command never cancels a render. Only `jobs cancel` does.
- `frameport schema NAME` prints the JSON Schema of an input or output. `frameport schema` lists the names.

## Render

```sh
frameport capabilities
frameport validate shot.json --worker desktop --output ./renders
frameport submit shot.json --worker desktop --output ./renders
frameport watch JOB_ID
```

`submit` also takes a [batch](manifest.md#batch). Use `watch --batch BATCH_ID` for it.

If only one worker exists, you can leave out `--worker`. With several workers, the shots go to whichever worker is free first. `--worker any` asks for that explicitly. [Which computer renders](jobs.md#which-computer-renders) explains the rules.

`frameport jobs wait JOB_ID` prints only the last event. Add `--timeout SECONDS` if you cannot wait without a limit. Exit code 6 then means that the render still runs.

## Look at jobs

```sh
frameport status
frameport jobs list
frameport jobs list --state failed
frameport jobs get JOB_ID
frameport jobs logs JOB_ID
```

```text
$ frameport jobs list --state failed
JOB               EXTERNAL ID  STATE   ATTEMPT  WORKER
job_6xf392s0xdx9  bad          failed  2        local
```

## Change jobs

```sh
frameport jobs cancel JOB_ID
frameport jobs retry JOB_ID
frameport batches retry-failed BATCH_ID
frameport jobs fetch JOB_ID --output ./somewhere-else
frameport queue pause
frameport queue resume
```

`cancel` returns before the render has stopped. Wait for the `job.cancelled` event. `queue pause` lets active renders finish and starts no new ones. A shot that was only loaded early goes back to the queue as a new attempt.

## Settings

```sh
frameport settings get
frameport settings get device_name
frameport settings set device_name "Render box"
```

A value is JSON. Plain text needs no JSON quotes.

| Setting | Default | Meaning |
| --- | --- | --- |
| `device_name` | `Frameport` | The name that paired devices see |
| `roles` | controller only | Whether this computer sends shots, renders for others, or both |
| `cache_limit_bytes` | 20 GiB | Size of the store for replays, mods and packs |
| `idle_timeout_seconds` | 600 | How long Minecraft stays open after a render |
| `max_retries` | 2 | Automatic repeats after a failure that may go away |
| `launch_at_login` | true | Used by the desktop app |
| `notifications` | true | Used by the desktop app |
| `prevent_sleep_while_rendering` | true | Keeps the computer and display awake during a render |
| `hide_game_window` | true | Renders without a visible game window. Only on Windows. `false` shows it |
| `spare_game` | `automatic` | Whether a second game loads the next shot while the current one renders. `automatic`, `on` or `off`. See [the next shot](#the-next-shot) |
| `discovery` | true | Find other devices on the network and be found. See [privacy](privacy.md#discovery) |
| `listen_port` | 0 | UDP port for paired devices. 0 picks a free one at each start |
| `update_channel` | `stable` | `stable` or `beta` |
| `automatic_updates` | true | Used by the desktop app |
| `flashback` | null | Where Minecraft with Flashback is installed. See the [quick start](quickstart.md#real-footage) |
| `simulated_renderer` | false | Offers the [test renderer](simulated-worker.md) |

## The next shot

A worker renders one shot at a time. On Windows, a second Minecraft can load the replay and the scene of the next shot meanwhile, so that its export starts as soon as the graphics card is free. The waiting game draws nothing, but it needs graphics memory and as much memory as the profile allows.

| `spare_game` | What happens |
| --- | --- |
| `automatic` | Frameport measures the current export, and starts the second game only if both fit |
| `on` | The second game always starts. Good for graphics cards with 12 GB or more |
| `off` | Shots are loaded one after the other |

`frameport status` on the worker shows its graphics card and the recommended value. If the graphics memory runs full or the second game fails, Frameport renders the shot again without it and starts no other one until the worker restarts. Elsewhere than on Windows nothing can be measured, so `automatic` means `off`.

Each report shows under `usage` how busy the computer was. `timing.held_ms` is how long a loaded shot waited for its turn.

## The service

One service runs per user. It holds the queue, talks to the workers and renders.

```sh
frameport service status
frameport service stop
frameport service stop --now
```

`stop` waits for the active render. `stop --now` ends it, and it starts again as a new attempt when the service returns. The next command that needs the service starts it again.

`frameport service run` runs it in the foreground, which helps when it does not start.

## Storage

```sh
frameport cache info
frameport cache evict --target-bytes 5000000000
```

Files that a waiting job or a profile needs are never removed.

## Support

```sh
frameport support preview
```

This prints a summary for a bug report. It contains versions, counts and the latest log lines, but no paths or device names. Nothing is sent anywhere. Read it before you share it.

## Environment

| Variable | Meaning |
| --- | --- |
| `FRAMEPORT_HOME` | Uses another data directory, and with it a separate service |
| `FRAMEPORT_LOG` | Log detail of the service, for example `debug` |
