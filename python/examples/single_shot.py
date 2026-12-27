"""Render one shot and print where its files are.

    python single_shot.py shot.json --output renders --worker desktop

Running it again with the same shot does not render twice.
"""

from __future__ import annotations

import argparse
import sys

from frameport import Client, FrameportError, JobProgress


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("manifest")
    parser.add_argument("--output", default="renders")
    parser.add_argument("--worker", help="a name from Client.capabilities(), or local")
    args = parser.parse_args()

    with Client() as client:
        report = client.validate(args.manifest, output_dir=args.output, worker=args.worker)
        for warning in report.warnings:
            print(f"warning: {warning}", file=sys.stderr)
        if not report.valid:
            for error in report.errors:
                print(f"{error.code}: {error.message}", file=sys.stderr)
            return 1

        submitted = client.submit(args.manifest, output_dir=args.output, worker=args.worker)
        job_id = submitted.jobs[0].id
        print(f"submitted {job_id}", file=sys.stderr)

        for event in client.watch(job_id, progress=True):
            if isinstance(event, JobProgress) and event.progress.frames_done is not None:
                total = event.progress.frames_total or "?"
                print(f"frame {event.progress.frames_done} of {total}", file=sys.stderr)

        job = client.job(job_id)
        if job.artifacts is None:
            reason = job.error.message if job.error else job.state
            print(f"{job_id} did not complete: {reason}", file=sys.stderr)
            return 1
        print(job.artifacts.video)
        print(job.artifacts.report)
        return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except FrameportError as error:
        sys.exit(str(error))
