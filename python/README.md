# Frameport for Python

A thin client for the Frameport service that runs on your computer. It uses the same local API as the `frameport` command. It needs Python 3.10 or newer and has no dependencies.

The client does not start the service. Start Frameport first.

## Install

From a checkout of this repository:

```sh
pip install ./python
```

## Render a shot

```python
from frameport import Client

with Client() as client:
    submitted = client.submit("shot.json", output_dir="renders", worker="desktop")
    job = client.wait(submitted.jobs[0].id)
    if job.artifacts:
        print(job.artifacts.video)
    elif job.error:
        print(job.error.code, job.error.message)
```

`client.capabilities()` lists the workers and profiles you can use. Submitting the same shot again returns the existing job, so repeating a call is safe.

[single_shot.py](examples/single_shot.py) also validates the shot and shows progress. [staged_shot.py](examples/staged_shot.py) collects a [scene](https://github.com/KibbeWater/frameport/blob/main/docs/scenes.md) with its skins and submits it.

## Watch without polling

`watch()` yields a `Snapshot` and then typed events as they happen. It ends when the job, or every shot in the batch, is finished.

```python
from frameport import Client, Event, JobCompleted

with Client() as client:
    for event in client.watch(batch_id="batch_42", after=load_cursor(), terminal_only=True):
        if isinstance(event, JobCompleted):
            use(event.artifacts.video)
        if isinstance(event, Event):
            save_cursor(event.cursor)
```

- `JobCompleted` means the files are verified and in place.
- Save the cursor after handling an event. Then pass it as `after` to continue later. If your program stops between the two steps, the event arrives again.
- Do not save the cursor of a `JobProgress` event. It belongs to an earlier event.
- A lost connection is resumed for you. If the service stays away for `reconnect_for` seconds (60 by default), you get `STREAM_ERROR`.
- `CURSOR_EXPIRED` means the saved cursor is too old. Start again without `after`. Finished shots are then listed again.
- A timeout, Ctrl-C or leaving the loop never cancels a render. Only `cancel()` does.

[batch.py](examples/batch.py) is a complete program that can be stopped and continued.

## Methods

| Method | Returns |
| --- | --- |
| `status()` | `Status` |
| `capabilities()` | `Capabilities` |
| `validate(manifest)` | `ValidationReport` |
| `submit(manifest, output_dir=...)` | `Submitted` |
| `submit_batch(manifest, output_dir=...)` | `Submitted` |
| `job(job_id)` | `Job` |
| `jobs(batch_id=, external_id=, project=, states=, limit=)` | `list[Job]` |
| `watch(job_id, batch_id=, after=, terminal_only=, progress=, timeout=)` | `Snapshot`, then `Event`s |
| `wait(job_id, timeout=)` | the finished `Job` |
| `wait_batch(batch_id, timeout=)` | `BatchSummary` |
| `cancel(job_id)` | `Job` |
| `retry(job_id)` | `Job` |
| `retry_failed(batch_id)` | `list[Job]` |
| `logs(job_id, attempt=)` | `list[AttemptLog]` |
| `fetch(job_id, output_dir)` | `Artifacts` |
| `call(method, params)` | parsed JSON, for every other method of the local API |

A manifest is a dictionary or the path of a JSON file. Relative input paths start at `base_dir`. That is the file's directory by default, or the current directory for a dictionary. `ShotManifest` and `BatchManifest` are typed dictionaries you can use to build one.

A client can be shared between threads. Iterate each watch from one thread. `Client.close()` ends all of them.

## Errors

Every failure of a request or connection raises `FrameportError`. It has a stable `code`, the `stage` that failed and `retryable`. The full details are in `info`.

```python
from frameport import FrameportError

try:
    client.retry(job_id)
except FrameportError as error:
    if not error.retryable:
        raise
```

A render that fails is not an exception. `wait()` returns its job with `error` set. Reading a manifest file raises the usual `OSError` or `ValueError`.

## Which service it uses

The client finds the service of the current user. Set `FRAMEPORT_HOME`, or pass `Client(home=...)`, if the service uses another data directory. Sockets and pipes that belong to another user are refused.

## Develop

```sh
cd python
uv run pytest
uvx ruff check . && uvx ruff format --check .
uvx --with pytest mypy
```

The tests use a scripted service and never touch your Frameport data. MIT licensed.
