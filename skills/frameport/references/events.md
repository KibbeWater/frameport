# Events

`frameport watch` prints events for one job, one batch or the whole queue:

```sh
frameport watch JOB_ID --terminal-only --jsonl
frameport watch --batch BATCH_ID --terminal-only --jsonl
frameport watch --jsonl
```

Each line is one JSON object with `schema_version`, `cursor`, `at` and `type`. The third form has no end. Do not use it to wait for a shot.

`frameport jobs wait JOB_ID --json` prints only the final event. `frameport jobs wait --batch BATCH_ID --json` does the same for a batch.

## Types

| Type | Meaning | With `--terminal-only` |
| --- | --- | --- |
| `job.completed` | The files are checked and in place. Has `artifacts` | yes |
| `job.failed` | The job ended. Has `error` | yes |
| `job.cancelled` | The job was cancelled. Has `error` | yes |
| `batch.finished` | Every shot of the batch has ended. Has `summary` | yes |
| `job.state` | The job moved to a new `state` | no |
| `job.assigned` | A worker took a pool job. Has `worker` | no |
| `job.progress` | Transfer or render progress. Needs `--progress` | no |
| `queue.changed` | The queue was paused or resumed | no |
| `hosted.changed` | This computer has more or less work for other computers | no |
| `worker.connection` | A worker connected or disconnected | no |
| `device.paired` | A device was paired, on either side | no |
| `device.joined` | Another member told this computer about a new device | no |
| `device.removed` | A device was removed from the network, here or on another member | no |
| `approval.requested`, `approval.decided` | The owner of a worker was asked, or has answered | no |

Ignore types that you do not know.

An attempt that Frameport repeats by itself is not reported as `job.failed`. You see the state go back to `queued`, and later a higher `attempt`.

## Sample of a batch

```json
{"schema_version":1,"cursor":"evt_16","at":"2026-12-27T03:03:46.253Z","type":"job.completed","batch_id":"batch_ym3e0wq48s03","job_id":"job_va9mwxcyd9np","attempt":1,"artifacts":{"video":"renders/sequence-001-v1.mp4","report":"renders/sequence-001-v1.json","log":"renders/sequence-001-v1.log"}}
{"schema_version":1,"cursor":"evt_22","at":"2026-12-27T03:03:46.393Z","type":"job.completed","batch_id":"batch_ym3e0wq48s03","job_id":"job_bj2r1hg8ywqy","attempt":1,"artifacts":{"video":"renders/sequence-002-v1.mp4","report":"renders/sequence-002-v1.json","log":"renders/sequence-002-v1.log"}}
{"schema_version":1,"cursor":"evt_28","at":"2026-12-27T03:03:46.541Z","type":"job.completed","batch_id":"batch_ym3e0wq48s03","job_id":"job_1ypfwxzv9ann","attempt":1,"artifacts":{"video":"renders/sequence-003-v1.mp4","report":"renders/sequence-003-v1.json","log":"renders/sequence-003-v1.log"}}
{"schema_version":1,"cursor":"evt_29","at":"2026-12-27T03:03:46.541Z","type":"batch.finished","batch_id":"batch_ym3e0wq48s03","summary":{"total":3,"completed":["job_va9mwxcyd9np","job_bj2r1hg8ywqy","job_1ypfwxzv9ann"],"failed":[],"cancelled":[]}}
```

Match a line to its shot through `job_id` and the output of `submit`.

A failure:

```json
{"schema_version":1,"cursor":"evt_43","at":"2026-12-27T03:04:15.682Z","type":"job.failed","job_id":"job_6xf392s0xdx9","attempt":1,"error":{"code":"RENDER_FAILED","stage":"render","message":"Simulated failure.","retryable":false}}
```

## Cursors

A cursor marks a place in the event history.

- Save the cursor of a line after you handled the line. If you stop in between, you see the event again. Handle an event so that a repeat does no harm.
- `--after CURSOR` continues after that event.
- Without `--after`, the watch starts with the outcomes that already exist and then follows live events. This is always safe.
- Do not save the cursor of a `job.progress` event.
- Events are kept for 30 days. An older or unknown cursor gives `CURSOR_EXPIRED` and exit code 11. Watch again without `--after`.

## Where errors go

With `--jsonl`, stdout holds only events. An error of the watch itself is one JSON line on stderr:

```json
{"error":{"code":"TIMEOUT","stage":"stream","message":"The time limit was reached. The render continues. Watch again to resume.","retryable":true}}
```

With `--json`, the error is the JSON value on stdout.

If the service restarts, `watch` reconnects by itself for up to 2 minutes.
