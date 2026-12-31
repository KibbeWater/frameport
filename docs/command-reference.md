# Command reference

Frameport 1.1.0. Generated from the command definitions.

| Global option | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--json` | boolean | no |  | Print one JSON value on stdout. Errors are printed as `{"error": ...}`. |

## `frameport status`

Show the queue, roles and current problems.

```sh
frameport status [OPTIONS]
```

Output: one value with `--json`. Schema: `status`. Exit codes: 0, 1, 2, 12.

## `frameport workers list`

List workers and whether they are connected.

```sh
frameport workers list [OPTIONS]
```

Output: one value with `--json`. Schema: `workers.list`. Exit codes: 0, 1, 2, 12.

## `frameport workers wait`

Block until a worker is connected, then print it like `list` does.

```sh
frameport workers wait [OPTIONS] <WORKER>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `WORKER` | string | yes |  | Device name, device ID or `local`. |
| `--timeout` | integer | no |  | Stop waiting after this many seconds. |

--timeout is at least 1. The output has one entry.

Output: one value with `--json`. Schema: `workers.list`. Exit codes: 0, 1, 2, 3, 6, 12, 14.

## `frameport capabilities`

Show live renderers, encoders, extensions, permissions and profiles.

```sh
frameport capabilities [OPTIONS]
```

Output: one value with `--json`. Schema: `capabilities`. Exit codes: 0, 1, 2, 12.

## `frameport profiles list`

List the newest revision of each profile.

```sh
frameport profiles list [OPTIONS]
```

Output: one value with `--json`. Schema: `profiles.list`. Exit codes: 0, 1, 2, 12.

## `frameport profiles show`

Show one profile.

```sh
frameport profiles show [OPTIONS] <PROFILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `PROFILE` | string | yes |  | Profile name or ID. |

Output: one value with `--json`. Schema: `profiles.get`. Exit codes: 0, 1, 2, 12, 14.

## `frameport profiles create`

Create a profile from an editable preset.

```sh
frameport profiles create [OPTIONS] --preset <PRESET> [NAME]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `NAME` | string | no |  | Name of the new profile. Defaults to the preset's name. |
| `--preset` | `preview`, `cinematic` | yes |  | Starting point. |

Output: one value with `--json`. Schema: `profiles.save`. Exit codes: 0, 1, 2, 3, 12.

## `frameport profiles save`

Save a profile document. Changed content becomes a new revision.

```sh
frameport profiles save [OPTIONS] <FILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `FILE` | path | yes |  | JSON file that matches the `profile` schema. |

Output: one value with `--json`. Schema: `profiles.save`. Exit codes: 0, 1, 2, 3, 12.

## `frameport profiles diff`

Report what a worker needs before it can use a profile.

```sh
frameport profiles diff [OPTIONS] --worker <WORKER> <PROFILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `PROFILE` | string | yes |  | Profile name or ID. |
| `--worker` | string | yes |  | Worker name or ID, or `local`. |

Output: one value with `--json`. Schema: `profiles.diff`. Exit codes: 0, 1, 2, 3, 4, 5, 8, 12, 14, 15.

## `frameport profiles sync`

Send a profile to a worker and activate it.

```sh
frameport profiles sync [OPTIONS] --worker <WORKER> <PROFILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `PROFILE` | string | yes |  | Profile name or ID. |
| `--worker` | string | yes |  | Worker name or ID, or `local`. |

Output: one value with `--json`. Schema: `profiles.sync`. Exit codes: 0, 1, 2, 3, 4, 5, 8, 12, 14, 15.

## `frameport profiles shader`

Show the presets and options of a profile's shader pack.

Includes what Euphoria Patches adds, if the profile has that mod.

```sh
frameport profiles shader [OPTIONS] <PROFILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `PROFILE` | string | yes |  | Profile name or ID. |
| `--settings` | path | no |  | Read values from an Iris settings file, the .txt next to a pack. |
| `--save` | boolean | no |  | Save these values in the profile instead of its preset and options. |

--save needs --settings.

Output: one value with `--json`. Schema: `profiles.shader`. Exit codes: 0, 1, 2, 3, 8, 12, 14.

## `frameport profiles delete`

Delete a profile that no job uses.

```sh
frameport profiles delete [OPTIONS] <PROFILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `PROFILE` | string | yes |  | Profile name or ID. |

Output: one value with `--json`. Schema: `profiles.delete`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport assets import`

Copy a mod, shader pack or resource pack into the object store.

```sh
frameport assets import [OPTIONS] --kind <KIND> <PATH>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `PATH` | path | yes |  | JAR, ZIP or unpacked folder. |
| `--kind` | `mod`, `shader`, `resource_pack` | yes |  | What the file is. |

Output: one value with `--json`. Schema: `assets.import`. Exit codes: 0, 1, 2, 3, 12.

## `frameport catalog search`

Search for projects.

```sh
frameport catalog search [OPTIONS] --minecraft <MINECRAFT> <QUERY>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `QUERY` | string | yes |  | Words to search for. |
| `--kind` | `mod`, `shader`, `resource_pack` | no | `mod` | Kind of project. |
| `--minecraft` | string | yes |  | Minecraft version that must be supported. |

Output: one value with `--json`. Schema: `catalog.search`. Exit codes: 0, 1, 2, 3, 12.

## `frameport catalog resolve`

Download a pinned release, for mods with their dependencies.

What a shader or resource pack requires is listed as a warning.

```sh
frameport catalog resolve [OPTIONS] --minecraft <MINECRAFT> <PROJECT>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `PROJECT` | string | yes |  | Project ID from `catalog search`. |
| `--kind` | `mod`, `shader`, `resource_pack` | no | `mod` | Kind of project. |
| `--minecraft` | string | yes |  | Minecraft version that must be supported. |

The output schema is the second one for a shader or resource pack.

Output: one value with `--json`. Schema: `catalog.resolve`, `catalog.resolve_pack`. Exit codes: 0, 1, 2, 3, 8, 12, 14.

## `frameport validate`

Check a shot or batch manifest without rendering.

Without `--worker` this works offline and does not need the service. Checks that could not run are listed under `unverified`.

```sh
frameport validate [OPTIONS] <FILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `FILE` | path | yes |  | Shot or batch manifest. Relative inputs resolve against its directory. |
| `--worker` | string | no |  | Also check against this worker, or every worker with `any`. Uses the service. |
| `--output` | path | no |  | Also check this directory for files that are in the way. |

With --worker, the service is used and started when needed.

Output: one value with `--json`. Schema: `validate`. Exit codes: 0, 1, 2, 3, 4, 5, 8, 9, 12, 13, 14.

## `frameport submit`

Queue a shot or batch. Repeating an identical submission is safe.

The manifest is a batch when it has a `shots` field. The request and its inputs are recorded durably before this returns.

```sh
frameport submit [OPTIONS] --output <OUTPUT> <FILE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `FILE` | path | yes |  | Shot or batch manifest. Relative inputs resolve against its directory. |
| `--worker` | string | no |  | Worker name or ID, `local`, or `any` for the next free worker. Defaults to the only worker, or `any` when there are several. |
| `--output` | path | yes |  | Directory on this machine for the finished files. |
| `--project` | string | no |  | Scope for `external_id`. Defaults to the manifest's directory. |

Output: one value with `--json`. Schema: `submit`. Exit codes: 0, 1, 2, 3, 4, 5, 8, 9, 12, 13, 14.

## `frameport jobs get`

Show one job.

```sh
frameport jobs get [OPTIONS] <JOB>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `JOB` | job_id | yes |  | Job ID. |

Output: one value with `--json`. Schema: `jobs.get`. Exit codes: 0, 1, 2, 12, 14.

## `frameport jobs list`

List jobs, oldest first.

```sh
frameport jobs list [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--batch` | batch_id | no |  | Only members of this batch. |
| `--state` | `queued`, `waiting_for_worker`, `paused`, `transferring`, `preparing`, `rendering`, `validating`, `returning`, `cancelling`, `completed`, `failed`, `cancelled`, repeatable | no |  | Only these states. Repeat or separate with commas. |
| `--external-id` | string | no |  | Only this caller-chosen ID. |
| `--project` | string | no |  | Only this project scope. |
| `--limit` | integer | no |  | Only the newest jobs, up to this many. |

Output: one value with `--json`. Schema: `jobs.list`. Exit codes: 0, 1, 2, 12.

## `frameport jobs cancel`

Ask for a job to stop. Returns before the worker confirms.

```sh
frameport jobs cancel [OPTIONS] <JOB>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `JOB` | job_id | yes |  | Job ID. |

Output: one value with `--json`. Schema: `jobs.cancel`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport jobs retry`

Queue a new attempt of a failed or cancelled job.

```sh
frameport jobs retry [OPTIONS] <JOB>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `JOB` | job_id | yes |  | Job ID. |

Output: one value with `--json`. Schema: `jobs.retry`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport jobs fetch`

Copy a finished result to another directory.

```sh
frameport jobs fetch [OPTIONS] --output <OUTPUT> <JOB>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `JOB` | job_id | yes |  | Job ID. |
| `--output` | path | yes |  | Destination directory on this machine. |

Output: one value with `--json`. Schema: `jobs.fetch`. Exit codes: 0, 1, 2, 3, 12, 13, 14, 15.

## `frameport jobs logs`

Print the log of each attempt.

```sh
frameport jobs logs [OPTIONS] <JOB>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `JOB` | job_id | yes |  | Job ID. |
| `--attempt` | integer | no |  | Only this attempt. |

Output: one value with `--json`. Schema: `jobs.logs`. Exit codes: 0, 1, 2, 12, 14.

## `frameport jobs wait`

Block until a job or batch ends, then print its final event.

```sh
frameport jobs wait [OPTIONS] <JOB|--batch <ID>>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `JOB` | job_id | no |  | Job ID. |
| `--batch` | batch_id | no |  | Batch ID, instead of a job. |
| `--timeout` | integer | no |  | Stop waiting after this many seconds. The render continues. |

Give exactly one of `JOB`, `--batch`.

--timeout is at least 1.

Output: one value with `--json`. Schema: `event`. Exit codes: 0, 1, 2, 3, 6, 7, 9, 10, 11, 12, 14.

## `frameport batches retry-failed`

Queue new attempts for failed and cancelled members only.

```sh
frameport batches retry-failed [OPTIONS] <BATCH>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `BATCH` | batch_id | yes |  | Batch ID. |

Output: one value with `--json`. Schema: `batches.retry_failed`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport queue pause`

Stop dispatching. The active shot finishes.

```sh
frameport queue pause [OPTIONS]
```

Output: one value with `--json`. Schema: `queue.pause`. Exit codes: 0, 1, 2, 12.

## `frameport queue resume`

Start dispatching again.

```sh
frameport queue resume [OPTIONS]
```

Output: one value with `--json`. Schema: `queue.resume`. Exit codes: 0, 1, 2, 12.

## `frameport devices identity`

Print this device's public ID.

```sh
frameport devices identity [OPTIONS]
```

Output: one value with `--json`. Schema: `devices.identity`. Exit codes: 0, 1, 2, 4, 12.

## `frameport devices internet`

Show an internet invitation or read one from standard input.

```sh
frameport devices internet [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--listen` | boolean | no |  | Publish an invitation on this worker. |

Both devices need internet pairing enabled. Read the invitation from standard input. With --listen use the second output schema.

Output: one value with `--json`. Schema: `devices.pair_connect`, `devices.internet_listen`. Exit codes: 0, 1, 2, 3, 4, 5, 12.

## `frameport devices list`

List the devices of your network and whether they are connected.

```sh
frameport devices list [OPTIONS]
```

Output: one value with `--json`. Schema: `devices.list`. Exit codes: 0, 1, 2, 12.

## `frameport devices discover`

Look for devices on the local network. Finding one grants nothing.

```sh
frameport devices discover [OPTIONS]
```

Output: one value with `--json`. Schema: `devices.discover`. Exit codes: 0, 1, 2, 12.

## `frameport devices pair`

Add a device to your network using a short code.

Run with `--listen` on one device. Enter its address and code on the other one. Each side joins every device the other one already trusts.

```sh
frameport devices pair [OPTIONS] <ADDRESS|--listen|--cancel>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `ADDRESS` | string | no |  | Address of the listening device, as host:port. |
| `--code` | string | no |  | Code shown on the listening device. Not with `--listen`, `--cancel`. |
| `--listen` | boolean | no |  | Show a code here and wait for the other device in the background. |
| `--cancel` | boolean | no |  | Stop listening. |

Give exactly one of `ADDRESS`, `--listen`, `--cancel`.

ADDRESS and --code are given together. The output schema is the second one with --listen and the third one with --cancel.

Output: one value with `--json`. Schema: `devices.pair_connect`, `devices.pair_listen`, `devices.pair_cancel`. Exit codes: 0, 1, 2, 3, 4, 12.

## `frameport devices revoke`

Remove a device from your network. Every member disconnects it.

```sh
frameport devices revoke [OPTIONS] <DEVICE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `DEVICE` | string | yes |  | Device ID or unique name. |

Output: one value with `--json`. Schema: `devices.revoke`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport devices permissions`

Show or change what a paired device may do here.

```sh
frameport devices permissions [OPTIONS] <DEVICE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `DEVICE` | string | yes |  | Device ID or unique name. |
| `--allow` | `submit_renders`, `sync_resource_packs`, `sync_shaders`, `change_settings`, `install_mods`, repeatable | no |  | Allow without asking. Repeatable. |
| `--ask` | `submit_renders`, `sync_resource_packs`, `sync_shaders`, `change_settings`, `install_mods`, repeatable | no |  | Ask for local approval each time. Repeatable. |
| `--deny` | `submit_renders`, `sync_resource_packs`, `sync_shaders`, `change_settings`, `install_mods`, repeatable | no |  | Refuse. Repeatable. |

Without --allow, --ask or --deny nothing changes.

Output: one value with `--json`. Schema: `devices.set_permissions`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport approvals list`

List requests that wait for a decision.

```sh
frameport approvals list [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--all` | boolean | no |  | Include decided requests. |

Output: one value with `--json`. Schema: `approvals.list`. Exit codes: 0, 1, 2, 12.

## `frameport approvals approve`

Allow the content. Check its source, version and digest first.

```sh
frameport approvals approve [OPTIONS] <APPROVAL>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `APPROVAL` | approval_id | yes |  | Approval ID. |

Output: one value with `--json`. Schema: `approvals.decide`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport approvals deny`

Refuse the content.

```sh
frameport approvals deny [OPTIONS] <APPROVAL>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `APPROVAL` | approval_id | yes |  | Approval ID. |

Output: one value with `--json`. Schema: `approvals.decide`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport cache info`

Show stored bytes, pinned bytes and the limit.

```sh
frameport cache info [OPTIONS]
```

Output: one value with `--json`. Schema: `cache.info`. Exit codes: 0, 1, 2, 12.

## `frameport cache evict`

Remove the least recently used objects that nothing needs.

```sh
frameport cache evict [OPTIONS] --target-bytes <BYTES>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--target-bytes` | integer | yes |  | Stop once the cache is this small. |

Output: one value with `--json`. Schema: `cache.evict`. Exit codes: 0, 1, 2, 12.

## `frameport settings get`

Print all settings, or one of them.

```sh
frameport settings get [OPTIONS] [KEY]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `KEY` | string | no |  | Setting name, for example `roles.worker`. |

With KEY, the output is only that value.

Output: one value with `--json`. Schema: `settings.get`. Exit codes: 0, 1, 2, 12, 14.

## `frameport settings set`

Change one setting.

```sh
frameport settings set [OPTIONS] <KEY> <VALUE>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `KEY` | string | yes |  | Setting name, for example `idle_timeout_seconds`. |
| `VALUE` | string | yes |  | JSON value. Text needs no quotes. |

Output: one value with `--json`. Schema: `settings.set`. Exit codes: 0, 1, 2, 3, 12, 14.

## `frameport support preview`

Print the redacted support bundle. Nothing is sent.

```sh
frameport support preview [OPTIONS]
```

Output: one value with `--json`. Schema: `support.preview`. Exit codes: 0, 1, 2, 12.

## `frameport service run`

Run the service in the foreground. Other commands do this for you.

```sh
frameport service run [OPTIONS]
```

Output: one value with `--json`. Schema: `service.stop`. Exit codes: 0, 1, 2, 12.

## `frameport service status`

Show whether the service is running. Never starts it.

```sh
frameport service status [OPTIONS]
```

Output: one value with `--json`. Schema: `service`. Exit codes: 0, 1, 2.

## `frameport service stop`

Finish the active shot, then stop the service.

```sh
frameport service stop [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--now` | boolean | no |  | Stop now. Active work is recovered on the next start. |

Output: one value with `--json`. Schema: `service`. Exit codes: 0, 1, 2.

## `frameport watch`

Follow a job or batch until it ends, one event per line.

Finished targets report their outcome at once. A lost connection is resumed from the last event. Ctrl-C, a closed pipe or `--timeout` only stop the observer. The render continues.

```sh
frameport watch [OPTIONS] <JOB|--batch <ID>>
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `JOB` | job_id | no |  | Job ID. |
| `--batch` | batch_id | no |  | Batch ID, instead of a job. |
| `--jsonl` | boolean | no |  | Print each event as one JSON line. A final error goes to stderr. |
| `--after` | cursor | no |  | Resume after this event, the `cursor` of the last one handled. |
| `--terminal-only` | boolean | no |  | Print only finished shots and the batch summary. Not with `--progress`. |
| `--progress` | boolean | no |  | Include rate-limited progress. Do not resume from its cursor. |
| `--timeout` | integer | no |  | Stop watching after this many seconds. The render continues. |

Give exactly one of `JOB`, `--batch`.

--timeout is at least 1. --json is not accepted. Use --jsonl.

Output: one `event` per line with `--jsonl`. Exit codes: 0, 1, 2, 3, 6, 7, 9, 10, 11, 12, 14.

## `frameport skills install`

Install the skill. Keeps files that you wrote or edited.

```sh
frameport skills install [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--target` | `codex`, `claude`, `both` | no | `both` | Agent to install for. |
| `--scope` | `project`, `user` | no | `project` | Current directory, or every project of this user. |
| `--dry-run` | boolean | no |  | Show what would change without writing. |
| `--force` | boolean | no |  | Also replace files that you wrote or edited. |

Output: one value with `--json`. Schema: `skills`. Exit codes: 0, 1, 2, 3, 13.

## `frameport skills status`

Compare installed files with this version of Frameport.

```sh
frameport skills status [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--target` | `codex`, `claude`, `both` | no | `both` | Agent to install for. |
| `--scope` | `project`, `user` | no | `project` | Current directory, or every project of this user. |

Output: one value with `--json`. Schema: `skills`. Exit codes: 0, 1, 2, 3.

## `frameport skills update`

Update installed skills. Keeps files that you edited.

```sh
frameport skills update [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--target` | `codex`, `claude`, `both` | no | `both` | Agent to install for. |
| `--scope` | `project`, `user` | no | `project` | Current directory, or every project of this user. |
| `--dry-run` | boolean | no |  | Show what would change without writing. |
| `--force` | boolean | no |  | Also replace files that you wrote or edited. |

Output: one value with `--json`. Schema: `skills`. Exit codes: 0, 1, 2, 3, 13, 14.

## `frameport skills uninstall`

Remove installed files that were not edited.

```sh
frameport skills uninstall [OPTIONS]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `--target` | `codex`, `claude`, `both` | no | `both` | Agent to install for. |
| `--scope` | `project`, `user` | no | `project` | Current directory, or every project of this user. |
| `--dry-run` | boolean | no |  | Show what would change without writing. |

Output: one value with `--json`. Schema: `skills`. Exit codes: 0, 1, 2, 3.

## `frameport describe`

Describe commands, arguments, exit codes and schemas.

```sh
frameport describe [OPTIONS] [COMMAND]...
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `COMMAND` | string, repeatable | no |  | Only this command or group, for example `jobs list`. |

Output: one value with `--json`. Schema: `description`. Exit codes: 0, 1, 2, 14.

## `frameport schema`

Print a JSON Schema, or list the available ones.

```sh
frameport schema [OPTIONS] [NAME]
```

| Argument | Type | Required | Default | Description |
| --- | --- | --- | --- | --- |
| `NAME` | string | no |  | Schema name, for example `shot` or `jobs.get`. |

Output: a JSON Schema, or a `schema_list` without NAME. Exit codes: 0, 1, 2, 14.

## `frameport mcp`

Serve the local MCP tools on stdin and stdout.

```sh
frameport mcp [OPTIONS]
```

Output: the MCP protocol. Exit codes: 0, 1, 2.

## Exit codes

| Code | Name | Meaning |
| --- | --- | --- |
| 0 | `success` | Success. For `watch` and `jobs wait`, every target completed. |
| 1 | `internal` | Unexpected internal failure. |
| 2 | `usage` | Unknown command or bad flags. |
| 3 | `invalid_input` | The manifest, an input or the request is not valid. Fix it before trying again. |
| 4 | `authorization_required` | Permission, approval or pairing is missing. |
| 5 | `worker_unavailable` | The worker or its renderer cannot be used now. |
| 6 | `timeout` | The time limit was reached. Renders continue. |
| 7 | `cancelled` | Every target was cancelled. |
| 8 | `incompatible_profile` | The worker cannot run this profile or version. |
| 9 | `render_failed` | Every target failed, or a render could not run or be verified. |
| 10 | `mixed` | A batch ended with more than one kind of outcome. |
| 11 | `stream` | The event stream or its reader was lost, or the cursor expired. Renders continue. |
| 12 | `service_unavailable` | The background service could not be reached or started. |
| 13 | `conflict` | The external ID, destination or file is already in use with other content. |
| 14 | `not_found` | The named item does not exist. |
| 15 | `delivery_failed` | Transfer, digest check or local publication failed. |

## Error codes

| Code | Exit code | Usually retryable |
| --- | --- | --- |
| `INVALID_MANIFEST` | 3 | no |
| `INVALID_INPUT` | 3 | no |
| `INPUT_MISSING` | 3 | no |
| `UNSUPPORTED_VERSION` | 3 | no |
| `UNSUPPORTED_SETTING` | 3 | no |
| `UNSUPPORTED_EXTENSION` | 3 | no |
| `UNSAFE_PATH` | 3 | no |
| `LIMIT_EXCEEDED` | 3 | no |
| `NOT_FOUND` | 14 | no |
| `EXTERNAL_ID_CONFLICT` | 13 | no |
| `INVALID_STATE` | 3 | no |
| `AUTHORIZATION_REQUIRED` | 4 | no |
| `PERMISSION_DENIED` | 4 | no |
| `PEER_REVOKED` | 4 | no |
| `PAIRING_FAILED` | 4 | no |
| `WORKER_UNAVAILABLE` | 5 | yes |
| `OUTCOME_UNKNOWN` | 5 | yes |
| `PROTOCOL_MISMATCH` | 8 | no |
| `PROFILE_MISMATCH` | 8 | no |
| `DEPENDENCY_MISSING` | 8 | no |
| `INSUFFICIENT_DISK` | 9 | no |
| `ACTIVATION_FAILED` | 8 | no |
| `RENDERER_UNAVAILABLE` | 5 | yes |
| `RENDER_FAILED` | 9 | no |
| `RENDERER_CRASHED` | 9 | yes |
| `OUTPUT_INVALID` | 9 | no |
| `TRANSFER_INTERRUPTED` | 15 | yes |
| `DIGEST_MISMATCH` | 15 | yes |
| `DESTINATION_EXISTS` | 13 | no |
| `DELIVERY_FAILED` | 15 | yes |
| `CANCELLED` | 7 | no |
| `TIMEOUT` | 6 | yes |
| `CURSOR_EXPIRED` | 11 | no |
| `STREAM_ERROR` | 11 | yes |
| `SERVICE_UNAVAILABLE` | 12 | yes |
| `UPDATE_REJECTED` | 1 | no |
| `INTERNAL` | 1 | no |
