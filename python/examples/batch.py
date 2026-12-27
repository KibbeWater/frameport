"""Render a batch and use each shot as soon as it is ready.

    python batch.py batch.json --output renders --checkpoint batch.cursor

Stop it at any time. Renders keep running, and running it again continues after
the last handled event.
"""

from __future__ import annotations

import argparse
import sys
from pathlib import Path

from frameport import BatchFinished, Client, Event, FrameportError, JobCompleted, JobFailed


def handle(event: Event) -> None:
    """An event can arrive twice, so this has to be safe to repeat."""
    if isinstance(event, JobCompleted):
        print(f"ready: {event.artifacts.video}", flush=True)
    elif isinstance(event, JobFailed):
        print(f"failed: {event.job_id}: {event.error.message}", flush=True)
    elif isinstance(event, BatchFinished):
        done = event.summary
        print(f"{len(done.completed)} of {done.total} shots completed", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("manifest")
    parser.add_argument("--output", default="renders")
    parser.add_argument("--worker")
    parser.add_argument("--checkpoint", type=Path, default=Path("batch.cursor"))
    args = parser.parse_args()

    with Client() as client:
        # The same batch again returns the existing jobs.
        submitted = client.submit_batch(args.manifest, output_dir=args.output, worker=args.worker)
        if submitted.batch_id is None:
            raise SystemExit("The service did not return a batch ID.")

        after = None
        if submitted.existing and args.checkpoint.exists():
            after = args.checkpoint.read_text(encoding="utf-8").strip()
        while True:
            try:
                for event in client.watch(
                    batch_id=submitted.batch_id, after=after, terminal_only=True
                ):
                    if isinstance(event, Event):
                        handle(event)
                        args.checkpoint.write_text(event.cursor, encoding="utf-8")
                break
            except FrameportError as error:
                if error.code != "CURSOR_EXPIRED" or after is None:
                    raise
                # Start over from a snapshot, which repeats finished shots.
                after = None

        jobs = client.jobs(batch_id=submitted.batch_id)
        return 0 if all(job.state == "completed" for job in jobs) else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except FrameportError as error:
        sys.exit(str(error))
