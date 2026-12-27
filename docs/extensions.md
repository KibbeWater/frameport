# Extensions

An extension hands extra data to a renderer, without a change to the manifest format. Its name contains a dot, so that names from different authors do not clash.

```json
{
  "extensions": {
    "com.example.actors": {
      "version": 1,
      "required": true,
      "data": { "count": 3 },
      "assets": { "path": "actors.json" }
    }
  }
}
```

| Field | Meaning |
| --- | --- |
| `version` | Version of the extension's own format |
| `required` | Whether the shot is useless without it. Default `false` |
| `data` | Any JSON value |
| `assets` | Optional. Names and paths of extra input files. The [rules for inputs](manifest.md#input-files) apply |

## What a worker supports

Each renderer lists its extensions and their versions:

```sh
frameport capabilities --json
```

```json
{"available":true,"encoders":["simulated-h264"],"extensions":{"frameport.simulation":1},"id":"frameport.simulated"}
```

If the worker lacks the extension, or has another version:

- A required one fails with `UNSUPPORTED_EXTENSION` before anything is sent.
- An optional one is left out. `validate` gives a warning.

## Available extensions

| Renderer | Extension |
| --- | --- |
| `minecraft.flashback` | none |
| `frameport.simulated` | `frameport.simulation`, for tests. See [simulated worker](simulated-worker.md#cause-a-failure) |

Extra actors, overlays and other additions to a scene are not possible with the Flashback renderer yet.

## For renderer authors

A renderer states its extensions in `RendererInfo::extensions`. It gets the data in the manifest of the job, and each asset as an input named `ext/<extension>/<asset>`. The trait is `Renderer` in `crates/core/src/traits.rs`.
