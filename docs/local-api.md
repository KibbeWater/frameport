# Local API

The service offers one API to all local clients. The command line, the desktop app, the Python client and the MCP server use it. There is no HTTP server and no network port.

For most programs `frameport … --json` or the [Python client](../python/README.md) is easier. Use the API directly if you need one lasting connection in another language.

## Connect

```sh
frameport service status --json
```

The field `endpoint` holds the address:

- **macOS:** a Unix socket, normally `run/service.sock` in the data directory. If that path is too long for a socket, the service uses another one. So read the address and do not guess it.
- **Windows:** a named pipe.

Only the same user can connect. The API has no password and no further login. Any program that runs as you can use it.

The service does not start by itself when you connect. `frameport status` starts it.

## Messages

Each message is one JSON object on one line, in UTF-8. A line may be up to 16 MiB.

Request:

```json
{"api_version":1,"id":3,"method":"jobs.get","params":{"job_id":"job_missing"}}
```

Response:

```json
{"id":3,"kind":"error","data":{"code":"NOT_FOUND","stage":"request","message":"Job job_missing was not found.","retryable":false}}
```

`id` is a number that you choose. The response repeats it. You can send several requests without waiting. Responses may arrive in another order. Leave out `params` if a method has none.

| `kind` | Meaning |
| --- | --- |
| `result` | The answer. `data` depends on the method |
| `error` | The request failed. `data` is an [error](jobs.md#errors) |
| `snapshot`, `event`, `heartbeat`, `end` | Parts of a watch |

The error has `id` 0 if the service could not read the request at all. It then closes the connection.

A wrong `api_version` gives `PROTOCOL_MISMATCH`. An unknown method gives `UNSUPPORTED_VERSION`.

## Watch

```json
{"api_version":1,"id":6,"method":"watch","params":{"job_id":"job_1smmnb2j2tw7","terminal_only":true}}
```

The answer is a stream with the same `id`:

1. One `snapshot`, with the current jobs and a `cursor`. If you watch everything, it holds all unfinished jobs and the 200 that finished last. `jobs.list` returns older ones.
2. An `event` for each change. Without `after`, the outcomes that already exist come first.
3. A `heartbeat` when nothing else has happened for a while. If you hear nothing for a minute, connect again.
4. `end`, when the job or batch is finished.

```json
{"id":6,"kind":"event","data":{"schema_version":1,"cursor":"evt_7","at":"2026-12-27T03:03:46.045Z","type":"job.completed","job_id":"job_1smmnb2j2tw7","attempt":1,"artifacts":{"video":"renders/shot-001-v1.mp4","report":"renders/shot-001-v1.json","log":"renders/shot-001-v1.log"}}}
{"id":6,"kind":"end"}
```

Parameters, all optional: `job_id` or `batch_id`, `after` with a cursor, `terminal_only` and `progress`. Without a job or batch you get everything, and the stream has no end.

To stop a watch, send the method `watch.cancel` with the same `id`, or close the connection. The render continues.

## Methods

| Group | Methods |
| --- | --- |
| Overview | `status`, `workers.list`, `capabilities` |
| Shots | `validate`, `submit`, `submit_batch`, `watch` |
| Jobs | `jobs.get`, `jobs.list`, `jobs.cancel`, `jobs.retry`, `jobs.fetch`, `jobs.logs`, `batches.retry_failed` |
| Queue | `queue.pause`, `queue.resume` |
| Profiles | `profiles.list`, `profiles.get`, `profiles.save`, `profiles.delete`, `profiles.diff`, `profiles.sync`, `profiles.shader`, `assets.import`, `catalog.search`, `catalog.resolve`, `catalog.resolve_pack` |
| Devices | `devices.list`, `devices.discover`, `devices.pair_listen`, `devices.pair_connect`, `devices.pair_cancel`, `devices.revoke`, `devices.set_permissions` |
| Approvals | `approvals.list`, `approvals.decide` |
| Other | `settings.get`, `settings.set`, `cache.info`, `cache.evict`, `support.preview`, `service.stop` |

[api-request.schema.json](../schemas/api-request.schema.json) describes the parameters of each method. [schemas/results](../schemas/results) has the result of each method. `frameport schema api_request` prints the same.

`submit` and `validate` take the manifest itself, not a path. `base_dir` is the directory for relative inputs. Paths in the API are absolute, because the service has no current directory.

## Example

```python
import json, socket, subprocess

status = subprocess.run(
    ["frameport", "service", "status", "--json"], capture_output=True, check=True
)
connection = socket.socket(socket.AF_UNIX)
connection.connect(json.loads(status.stdout)["endpoint"])
stream = connection.makefile("rw")

stream.write(json.dumps({"api_version": 1, "id": 1, "method": "status"}) + "\n")
stream.flush()
print(json.loads(stream.readline())["data"]["state"])
```

```text
ready
```

This works on macOS. Windows needs a named pipe client.
