# Agents and scripts

An agent should submit a shot, leave it alone, and come back when the video is ready. Everything here is built for that.

- `submit` returns at once and can be repeated safely.
- Renders continue without the agent.
- `watch` ends by itself when the work ends. Nobody has to poll.
- A finished shot is announced only when its files are checked and in place.

## Skill

The skill teaches an agent this way of working. It is a folder in the [Agent Skills](https://agentskills.io) format and comes with the program.

```sh
cd my-project
frameport skills install
```

| Agent | Project | User |
| --- | --- | --- |
| Codex | `.agents/skills/frameport` | `~/.agents/skills/frameport` |
| Claude Code | `.claude/skills/frameport` | `~/.claude/skills/frameport` |

Choose with `--target codex`, `--target claude` or `--target both`, and with `--scope project` or `--scope user`. The default is both agents and the current project. `--dry-run` shows what would happen.

After an update of Frameport:

```sh
frameport skills status
frameport skills update
```

A file that you edited is kept, and `status` calls it `edited`. `--force` replaces it. `skills uninstall` removes only files that are unchanged.

The agent needs permission to run `frameport`, and `frameport` must be on its `PATH`. Some agents run commands in a sandbox. The sandbox then has to allow the connection to the local socket and the writing of the output directory.

The source of the skill is [skills/frameport](../skills/frameport/SKILL.md).

## The loop

```sh
frameport capabilities --json
frameport validate batch.json --worker desktop --output ./renders --json
frameport submit batch.json --worker desktop --output ./renders --json
frameport watch --batch BATCH_ID --terminal-only --jsonl
```

Run the last command in the background. Each line is one finished shot. The command exits after the last one: 0 if all completed, 10 for mixed results.

After an interruption, watch again. Add `--after CURSOR` with the cursor of the last line you handled. If the job ID is lost, `frameport jobs list --external-id ID --json` finds it.

[examples/agent.sh](../examples/agent.sh) does all of this in a short shell script. [examples/render.sh](../examples/render.sh) renders a single shot.

## MCP

`frameport mcp` is an MCP server on stdin and stdout. It is meant for agents that cannot run commands. It has these tools:

| Tool | Does the same as |
| --- | --- |
| `capabilities` | `frameport capabilities` |
| `validate` | `frameport validate` |
| `submit` | `frameport submit` |
| `get_job`, `list_jobs` | `frameport jobs get`, `jobs list` |
| `wait_for_job` | `frameport jobs wait` |
| `cancel_job`, `retry_job` | `frameport jobs cancel`, `jobs retry` |
| `job_logs` | `frameport jobs logs` |

There is no tool for approvals, permissions, pairing or settings. Those stay with people.

Add it to Claude Code or Codex:

```sh
claude mcp add frameport -- frameport mcp
codex mcp add frameport -- frameport mcp
```

Other clients usually take this form:

```json
{
  "mcpServers": {
    "frameport": { "command": "frameport", "args": ["mcp"] }
  }
}
```

`wait_for_job` returns after 50 seconds at the latest, unless `timeout_seconds` says otherwise. If the result has `"finished": false`, the render continues. Call the tool again and pass the returned `cursor` as `after`.

Paths in `manifest_path` and `output_directory` are relative to the directory in which the client starts the server. Use absolute paths if you are not sure.

The commands that add the server follow the documentation of the two agents. The server itself was tested with a plain MCP client, not with every agent.

## Python

[The Python client](../python/README.md) has no dependencies and typed events.

```python
from frameport import Client

with Client() as client:
    submitted = client.submit("shot.json", output_dir="renders", worker="desktop")
    job = client.wait(submitted.jobs[0].id)
```

## Other languages

Run the command line with `--json`, or speak the [local API](local-api.md).
