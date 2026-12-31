---
name: frameport
description: Render shots from Minecraft Flashback replays to checked MP4 or ProRes files with the frameport command, on this computer or a paired one. Use when the user asks to render, export or re-render a replay shot or sequence, to follow or resume a Frameport render, or mentions Frameport, a render worker or the render queue.
license: MIT
compatibility: Needs the frameport command on PATH and permission to run it. macOS or Windows.
---

# Frameport

Frameport queues shots, renders them on a worker and puts a checked MP4 in a local directory. A background service does the work. Renders continue when your command, your turn or your session ends.

You decide nothing creative here. Framing, camera moves, tick ranges, style and the edit come from the user or from the skill that called this one. If a value is missing, ask. Do not invent it.

## Rules

1. Submit a shot once. Afterwards only watch it. A tool timeout is not a failed render.
2. If you are not sure that a submission arrived, run the identical `submit` again. It returns the existing job with `"existing": true`.
3. Do not poll `jobs get` in a loop. `watch` waits for you.
4. Use a video only after `job.completed`. Take its path from `artifacts.video`.
5. Never approve content, change permissions or pair devices on your own. Those are the user's decisions.
6. Read `error.code`, not the message text. Act on it as [errors](references/errors.md) says.

## Workflow

### 1. See what is available

```sh
frameport capabilities --json
```

Use a worker whose `connected` and `info.accepting_jobs` are true and that lists the renderer you need with `"available": true`. Use a profile name from `profiles`. `local` is this computer. With more than one worker, pass `--worker NAME` for a particular one, or `--worker any` to let the next free worker take each shot. Without `--worker`, several workers share the shots in this way.

If no worker or profile fits, stop and tell the user what is missing. [Permissions](references/permissions.md) and [recovery](references/recovery.md) list the usual reasons.

### 2. Write and validate the manifest

One JSON file holds one shot, or a batch of shots with the same profile. Start from [shot.json](assets/example/shot.json) or [batch.json](assets/example/batch.json). [Manifest](references/manifest.md) explains each field.

- Give each shot an `external_id` that says what it is and which version, for example `intro-shot-003-v2`. Changed content needs a new ID and a new filename.
- For compositing, a shot can also be a ProRes master, a cut-out with alpha or a depth pass, and it can deliver the camera of every frame. A mod can add people, props and sets. [Manifest](references/manifest.md) has the settings and the rules for scenes.
- Keep manifests in one directory of the project, next to their inputs. Input paths are relative to the manifest.

```sh
frameport validate shot.json --worker local --output ./renders --json
```

Continue only when `valid` is true. Check that `expected_frames` is what the user wants. Read `warnings` and `unverified`, and tell the user about any that matter.

### 3. Submit once

```sh
frameport submit shot.json --worker local --output ./renders --json
```

Write down `jobs[].id`, `batch_id` and `cursor`. Then tell the user that the render is queued.

### 4. Watch in the background

Start this as a background command, so that you can do other work:

```sh
frameport watch JOB_ID --terminal-only --jsonl
frameport watch --batch BATCH_ID --terminal-only --jsonl
```

It prints one JSON object per line and exits when the job, or the whole batch, has ended. In a batch each shot can be used as soon as its own `job.completed` line appears. Save the `cursor` of the last line you handled.

If you cannot run background commands, wait in the foreground for less than your tool's time limit:

```sh
frameport jobs wait JOB_ID --timeout 60 --json
```

Exit code 6 with `TIMEOUT` means that the render still runs. Wait again. Do not submit again.

### 5. Use the files

```json
{"schema_version":1,"cursor":"evt_7","at":"2026-12-27T03:03:46.045Z","type":"job.completed","job_id":"job_1smmnb2j2tw7","attempt":1,"artifacts":{"video":"renders/shot-001-v1.mp4","report":"renders/shot-001-v1.json","log":"renders/shot-001-v1.log"}}
```

The files are complete and checked at this point. Paths are relative to the directory in which you ran `submit`, unless `--output` was absolute. The report holds the measured size, frame rate, duration and frame count under `media.info`, and what was replaced under `substitutions`. `artifacts.files` lists extra files, such as a camera track, if there are any. For a shot with a scene, also read `scene.warnings` in the report.

## After an interruption

Look for the job before you do anything else:

```sh
frameport jobs list --external-id intro-shot-003-v2 --json
```

Then watch it again. Add `--after CURSOR` to skip what you already handled. Without a cursor, `watch` first repeats every outcome that already exists, so nothing is lost. [Recovery](references/recovery.md) covers lost cursors, lost files and retries.

## When something fails

| You see | Do this |
| --- | --- |
| `AUTHORIZATION_REQUIRED` | Stop. Tell the user what needs approval and on which worker. After they approve, run `frameport jobs retry JOB_ID`, or validate again if nothing was submitted |
| `PERMISSION_DENIED`, `PEER_REVOKED` | Stop. The owner of the worker said no. Do not look for a way around it |
| `EXTERNAL_ID_CONFLICT`, `DESTINATION_EXISTS` | Use a new version in `external_id` and `filename`. Never delete the user's file |
| `INVALID_MANIFEST`, `INPUT_MISSING`, other exit code 3 | Correct the manifest and validate again |
| `state` is `waiting_for_worker` | The worker is off or out of reach. The job starts when it returns. Tell the user |
| `retryable` is true on `job.failed` | Frameport already retried by itself. Try `frameport jobs retry JOB_ID` once, then report the error |
| `RENDER_FAILED`, `OUTPUT_INVALID` | Read `frameport jobs logs JOB_ID`, then report what it says |

## References

- [commands](references/commands.md): every command, flag, exit code and error code
- [manifest](references/manifest.md): shots, batches, inputs, frame counts, passes and scenes
- [events](references/events.md): event types, cursors and sample output
- [errors](references/errors.md): exit codes, error codes and what to do
- [permissions](references/permissions.md): approvals and what a worker may refuse
- [recovery](references/recovery.md): timeouts, retries, lost cursors and lost files

`frameport describe COMMAND --json` and `frameport schema NAME` describe the installed version. If they differ from these files, they are right.

## Try it without Minecraft

[assets/example](assets/example/README.md) holds a profile, a shot and a batch for the simulated renderer. It draws a test pattern and needs no game.
