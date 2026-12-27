# Recovery

Jobs live in the background service. They survive the end of your command, your session and a restart of the service. So the first step is always to look, not to submit.

## Your tool timed out

```sh
frameport jobs wait JOB_ID --timeout 60 --json
```

If it ends with `TIMEOUT` and exit code 6, the render continues. Run the same command again, or start `frameport watch JOB_ID --terminal-only --jsonl` in the background. Stopping a watch never cancels a render.

## You lost the job ID

```sh
frameport jobs list --external-id intro-shot-003-v2 --json
```

An empty list means that the shot was never accepted. Submit it. If several jobs appear, they are from different projects. Compare `project` and `artifacts.video`.

You can also run the identical `submit` command again. If the job exists, you get it back with `"existing": true` and nothing is rendered twice. Use the same manifest directory or the same `--project`.

## You lost your place in the events

`CURSOR_EXPIRED` means that the cursor is too old or not from this service. Watch again without `--after`. You first get the outcome of every shot that has already ended.

## The job waits for a worker

`frameport jobs get JOB_ID --json` shows `"state": "waiting_for_worker"`. The worker is off, asleep or out of reach. Tell the user. The job starts or continues when the worker is back. There is nothing to repeat.

## A job failed

```sh
frameport jobs logs JOB_ID
frameport jobs retry JOB_ID
```

Frameport repeats failures that may go away by itself, twice by default. A `job.failed` event comes after that. `retry` starts a new attempt with the same frozen inputs and profile. It keeps the job ID.

If the cause is in the manifest, the inputs or the profile, `retry` does not help. Correct it and submit it with a new `external_id` and a new filename.

## A batch ended with mixed results

Exit code 10. `batch.finished` lists the job IDs under `completed`, `failed` and `cancelled`. Use the completed shots. For the others:

```sh
frameport batches retry-failed BATCH_ID
frameport watch --batch BATCH_ID --after CURSOR --terminal-only --jsonl
```

Pass the cursor of the `batch.finished` line. Then you only see what is new.

## The video is gone

```sh
frameport jobs fetch JOB_ID --output ./renders-again --json
```

This copies the delivered files once more. It also delivers a video that could not be written the first time and is still on the worker. A worker keeps those for 7 days.

`NOT_FOUND` means that the delivered video was moved, deleted or changed. Then only a new render helps. Submit the shot with a new `external_id`.

## Stop a render

```sh
frameport jobs cancel JOB_ID
```

Only when the user asks. The command returns at once. The job has ended when a `job.cancelled` event arrives.

## The service does not answer

Most commands start the service when it is not running. `SERVICE_UNAVAILABLE` means that this failed. Check `frameport service status`, try once more, and report the message if it stays.
