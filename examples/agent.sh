#!/bin/sh
# How an agent works with Frameport: submit once, leave, come back for footage.
#
#   ./agent.sh submit batch.json ./renders [worker]   returns at once
#   ./agent.sh collect                                handles each finished shot
#   ./agent.sh find EXTERNAL_ID                       finds a shot without any notes
#
# `collect` can be stopped at any time. Renders continue, and the next `collect`
# goes on after the last shot that was handled. It exits like `frameport watch`:
# 0 when every shot completed, 10 for mixed results. Needs jq.
set -eu

# The agent's notes: the batch ID and the last handled event.
notes=${FRAMEPORT_AGENT_NOTES:-.frameport-agent}

submit() {
    submitted=$(frameport submit "$1" --worker "${3:-local}" --output "$2" --json)
    batch=$(printf '%s\n' "$submitted" | jq -er '.batch_id')
    mkdir -p "$notes"
    # Notes about another batch do not apply to this one.
    [ "$(cat "$notes/batch" 2>/dev/null)" = "$batch" ] || rm -f "$notes/cursor"
    echo "$batch" >"$notes/batch"
    printf '%s\n' "$submitted" | jq -r '.jobs[] | "\(.id) \(.external_id)"'
}

# Put the real work here. An event can arrive twice, so it must be safe to repeat.
handle() {
    printf '%s\n' "$1" | jq -r '
        if .type == "job.completed" then "ready \(.artifacts.video)"
        elif .type == "batch.finished" then "finished \(.summary.completed | length) of \(.summary.total)"
        else "\(.type) \(.job_id): \(.error.message)" end'
}

collect() {
    set -- --batch "$(cat "$notes/batch")" --terminal-only --jsonl
    if [ -s "$notes/cursor" ]; then
        set -- "$@" --after "$(cat "$notes/cursor")"
    fi
    {
        status=0
        frameport watch "$@" 2>"$notes/stderr" || status=$?
        echo "$status" >"$notes/status"
    } | while IFS= read -r event; do
        handle "$event"
        # Only after the event was handled.
        printf '%s\n' "$event" | jq -r '.cursor' >"$notes/cursor.new"
        mv "$notes/cursor.new" "$notes/cursor"
    done
    if grep -q CURSOR_EXPIRED "$notes/stderr"; then
        # The history is gone. A fresh snapshot lists every finished shot again.
        rm "$notes/cursor"
        collect
        return
    fi
    cat "$notes/stderr" >&2
    return "$(cat "$notes/status")"
}

find_shot() {
    frameport jobs list --external-id "$1" --json |
        jq -r '.[] | "\(.id) \(.state) \(.artifacts.video // "")"'
}

command=$1
shift
case $command in
submit) submit "$@" ;;
collect) collect ;;
find) find_shot "$@" ;;
*)
    echo "unknown command: $command" >&2
    exit 2
    ;;
esac
