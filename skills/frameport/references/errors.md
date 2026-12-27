# Errors and exit codes

Every failure has the same shape:

```json
{"error":{"code":"DESTINATION_EXISTS","stage":"preflight","message":"'shot-001-v1.mp4' already exists in the output directory and was left alone. Move it away and retry, or submit the shot with a new filename.","retryable":false}}
```

`code` and exit codes are stable. `message` is text for people and may change. `required` and `available` appear when versions or amounts do not match. `details` may hold more, for example `more` with further problems of the same request.

`retryable` says whether the same thing may work later without a change. For `TIMEOUT` and `STREAM_ERROR` it means that you should watch again, not that you should submit again.

## Exit codes

| Code | Meaning | Next step |
| --- | --- | --- |
| 0 | Success. For a watch, everything completed | Use the files |
| 1 | Unexpected internal failure | Report it |
| 2 | Wrong command or flag | Check `frameport describe COMMAND --json` |
| 3 | The manifest, an input or the request is not valid | Correct it |
| 4 | Permission, approval or pairing is missing | Tell the user. See [permissions](permissions.md) |
| 5 | The worker or its renderer cannot be used now | Check `frameport capabilities --json` |
| 6 | Your time limit was reached | Wait again. The render continues |
| 7 | Everything was cancelled | Ask before you start it again |
| 8 | The worker cannot run this profile or version | Run `frameport profiles diff PROFILE --worker NAME --json` |
| 9 | Everything failed | Read `error` in the event, then the logs |
| 10 | A batch ended with mixed results | Use the completed shots. See [recovery](recovery.md) |
| 11 | The stream was lost or the cursor expired | Watch again without `--after` |
| 12 | The service could not be reached or started | Try once more, then report it |
| 13 | The ID, file or destination is already in use | Use a new ID and filename |
| 14 | The named thing does not exist | Check the name or ID |
| 15 | Transfer, check or local delivery failed | Read `error`, then `frameport jobs retry JOB_ID` |

A job that ends badly gives exit code 9 from `watch` and `jobs wait`, whatever its error code is. This includes `AUTHORIZATION_REQUIRED` and `PEER_REVOKED`. Look at `error.code` in the event.

## Codes you may meet

| Code | Meaning | Next step |
| --- | --- | --- |
| `INVALID_MANIFEST`, `INVALID_INPUT` | A field or argument is wrong | Correct it |
| `INPUT_MISSING` | An input file was not found | Check the path in the manifest |
| `UNSAFE_PATH` | An input leads outside the manifest's directory | Move the file, or use its absolute path if the user wants that |
| `UNSUPPORTED_VERSION` | The schema or service version does not match | Compare with `capabilities` |
| `UNSUPPORTED_SETTING` | The worker cannot do this size, encoder or option | Ask the user for another value. Do not lower quality on your own |
| `UNSUPPORTED_EXTENSION` | A required extension is missing on the worker | Tell the user |
| `EXTERNAL_ID_CONFLICT` | This ID belongs to other content | Use a new version in the ID and filename |
| `DESTINATION_EXISTS` | A file is in the way. It was not touched | Use a new filename |
| `AUTHORIZATION_REQUIRED` | The owner of the worker has to approve something | See [permissions](permissions.md) |
| `PERMISSION_DENIED` | The owner declined or does not allow it | Stop and tell the user |
| `PEER_REVOKED` | The two devices are no longer paired | Stop and tell the user |
| `WORKER_UNAVAILABLE` | The worker is not connected | A submitted job waits for it by itself |
| `RENDERER_UNAVAILABLE` | The worker cannot render with this renderer | Read `problems` of the renderer in `capabilities` |
| `PROFILE_MISMATCH`, `DEPENDENCY_MISSING` | The worker has other versions, or lacks a mod or pack | Show the user the output of `profiles diff` |
| `INSUFFICIENT_DISK` | Too little free space | Tell the user on which computer |
| `RENDER_FAILED`, `RENDERER_CRASHED` | The render stopped | Read `frameport jobs logs JOB_ID` |
| `OUTPUT_INVALID` | The video does not match the request, so it was not delivered | Read `details`, then report it |
| `OUTCOME_UNKNOWN` | The worker cannot say how the attempt ended | Frameport does not repeat it by itself. Ask the user before `jobs retry` |
| `TRANSFER_INTERRUPTED`, `DIGEST_MISMATCH`, `DELIVERY_FAILED` | Files did not arrive intact | `frameport jobs retry JOB_ID` |
| `INVALID_STATE` | The action does not fit the job's state | Read the state with `jobs get` once |

[commands](commands.md) lists all codes with their exit codes.
