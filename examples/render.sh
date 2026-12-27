#!/bin/sh
# Render one shot and print the paths of its video and report.
#
#   ./render.sh shot.json ./renders [worker]
#
# It is safe to run this again. The same shot is never rendered twice.
# Needs jq.
set -eu

manifest=$1
output=$2
worker=${3:-local}

if ! report=$(frameport validate "$manifest" --worker "$worker" --json); then
    printf '%s\n' "$report" | jq -r '.errors[]? | "\(.code): \(.message)"' >&2
    exit 1
fi

job=$(frameport submit "$manifest" --worker "$worker" --output "$output" --json | jq -er '.jobs[0].id')
echo "submitted $job" >&2

# Listens to one event stream until the shot ends. Do not call `jobs get` in a loop.
status=0
event=$(frameport jobs wait "$job" --json) || status=$?
if [ "$status" -ne 0 ]; then
    printf '%s\n' "$event" | jq -r '.error | "\(.code): \(.message)"' >&2
    exit "$status"
fi
printf '%s\n' "$event" | jq -r '.artifacts.video, .artifacts.report'
