# Jobs and errors

## States

| State | Meaning |
| --- | --- |
| `queued` | Recorded. Its turn has not come |
| `waiting_for_worker` | The chosen worker is not connected, or for a pool job no worker is. The job starts when one returns |
| `paused` | The queue is paused |
| `transferring` | Inputs and profile content go to the worker |
| `preparing` | The worker has the shot. It sets up the game, or waits for the shot before it |
| `rendering` | The export runs |
| `validating` | The worker checks the video |
| `returning` | The video comes back and is checked again |
| `cancelling` | The worker has been asked to stop |
| `completed` | The files are in place. Final |
| `failed` | Final, until you retry it |
| `cancelled` | Final, until you retry it |

A job is `completed` only after the video, report, log and extra files are complete, checked and in the output directory. The video appears last.

A worker gets the next shot while the current one renders, so two shots can be active at once. Only one of them is `rendering`.

## Which computer renders

`--worker` decides:

| Value | The shot goes to |
| --- | --- |
| A device name or ID | That worker. The shot waits for it if it is away |
| `local` | This computer |
| `any` | The next free worker of the [network](pairing.md) |
| Nothing | The only worker if there is one, otherwise `any` |

A shot with `any` is a pool job. The job's `worker` is `pool` until a worker takes it, and `pool` is `true`. A worker with nothing to render takes the next pool job first. A busy worker takes one as its next shot only when no other worker is free. So a faster computer renders more shots of a batch, and the shots of a batch can finish out of order.

A worker takes a pool job only if it has the renderer and the settings the shot needs. If it refuses the shot anyway, for example because its owner does not allow it or a version does not fit, the shot goes to another worker. This is no repeat and does not count against `max_retries`. The job fails only if no worker is left. The job's log says when a shot moved on.

If a worker goes away before it has accepted the shot, the shot goes back to the pool as a new attempt. Once a worker has accepted it, the shot stays there, because that worker may already be rendering it. Each repeat and each `retry` goes back to the pool too.

## Files

For `shot-001-v1.mp4` you get:

- `shot-001-v1.mp4`, the video
- `shot-001-v1.json`, the report: the manifest, measured media values, replaced settings, timing and the load of the computer. `frameport schema report` prints its schema
- `shot-001-v1.log`, the log of the attempt

If the shot asked for a [camera track](manifest.md#camera-track), or the mod of its [scene](scenes.md#files) wrote files, they are in `shot-001-v1.files/`. The report lists them with size and digest.

Existing files are never replaced. `DESTINATION_EXISTS` tells you what is in the way.

## What is checked

The video is decoded completely. Its size, frame rate, duration, frame count, codec and audio track are compared with the request. [The rule for frames](manifest.md#ticks-and-frames) allows 2 frames of difference. Speed, timelapse and freeze keyframes change the expected number. A video that does not match is not delivered.

The check does not judge the picture. It cannot see a wrong camera or a missing shader.

## Retries

Failures that may go away, such as a crash or a lost connection, are repeated automatically. The setting `max_retries` limits this. It is 2 by default. The first pause is about 5 seconds and grows up to 5 minutes. Such an attempt shows up as a return to `queued`, not as `job.failed`.

If a worker cannot say how an attempt ended, the job fails with `OUTCOME_UNKNOWN`. Frameport does not repeat it by itself, because the first attempt might still be running.

`frameport jobs retry JOB_ID` starts a new attempt with the same inputs and the same profile revision. To change something, submit a new shot.

If a finished video could not be delivered, for example because your disk is full, the worker keeps it for 7 days. `retry` or `jobs fetch` then delivers it without rendering again. The worker deletes it earlier only if the check on your side finds that the video itself is bad, or if you cancel the job.

## Events

`frameport watch` and the [local API](local-api.md) report changes as events. `frameport schema event` prints the schema.

| Type | Sent when |
| --- | --- |
| `job.state` | A job changes its state |
| `job.assigned` | A worker takes a [pool job](#which-computer-renders) |
| `job.progress` | Bytes or frames advance. At most twice per second. Not stored |
| `job.completed`, `job.failed`, `job.cancelled` | A job ends |
| `batch.finished` | The last job of a batch ends |
| `queue.changed` | The queue is paused or resumed |
| `hosted.changed` | The amount of unfinished work for other computers changes |
| `worker.connection` | A worker connects or disconnects |
| `device.paired` | A device was paired, on either side |
| `device.joined` | Another member told this computer about a new device |
| `device.removed` | A device was removed from the network, here or on another member |
| `approval.requested`, `approval.decided` | Someone has to approve something, or has decided |

```json
{"schema_version":1,"cursor":"evt_7","at":"2026-12-27T03:03:46.045Z","type":"job.completed","job_id":"job_1smmnb2j2tw7","attempt":1,"artifacts":{"video":"renders/shot-001-v1.mp4","report":"renders/shot-001-v1.json","log":"renders/shot-001-v1.log"}}
```

A `cursor` marks a place in the history. Pass it as `--after` to continue there. The history goes back 30 days. An older or unknown cursor gives `CURSOR_EXPIRED`. Then watch without a cursor. You first get every outcome that exists.

`job.progress` repeats the cursor of an earlier event. Do not store it.

## Errors

Every error has a stable `code`, the `stage` in which it happened, a `message` for people and `retryable`. Some have `required` and `available`, or `details`.

```json
{"error":{"code":"NOT_FOUND","stage":"request","message":"Job job_missing was not found.","retryable":false}}
```

[The command reference](command-reference.md#error-codes) lists all codes and [exit codes](command-reference.md#exit-codes). These need an explanation:

| Code | What to do |
| --- | --- |
| `EXTERNAL_ID_CONFLICT` | You changed a shot but kept its ID. Give it a new ID and filename |
| `DESTINATION_EXISTS` | Move the file away, or choose a new filename |
| `AUTHORIZATION_REQUIRED` | Approve the content [on the worker](pairing.md#approvals), then retry |
| `PERMISSION_DENIED` | The worker's owner declined |
| `RENDERER_UNAVAILABLE` | Look at `problems` in `frameport capabilities --json` |
| `PROFILE_MISMATCH`, `DEPENDENCY_MISSING` | Run `frameport profiles diff` |
| `OUTPUT_INVALID` | Read the differences in `details` and the log |
| `OUTCOME_UNKNOWN` | Check the worker, then decide whether to retry |
| `TIMEOUT` | Your own limit was reached. The render continues |

`watch` and `jobs wait` translate the outcome into an exit code: 0 for completed, 7 for cancelled, 9 for failed and 10 for a mixed batch. A failed job always gives 9. The reason is in `error.code`.
