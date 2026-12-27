# Manifest

A manifest is a JSON file with one shot or one batch. `frameport schema shot` and `frameport schema batch` print the full schemas.

## One shot

```json
{
  "schema_version": 1,
  "external_id": "intro-shot-003-v2",
  "renderer": "minecraft.flashback",
  "profile": "cinematic",
  "inputs": {
    "replay": "replay.zip",
    "editor_state": "shot-003.json"
  },
  "settings": {
    "width": 1080,
    "height": 1920,
    "fps": 60,
    "start_tick": 400,
    "end_tick": 520,
    "audio": true
  },
  "output": {
    "filename": "intro-shot-003-v2.mp4",
    "format": "mp4"
  }
}
```

| Field | Meaning |
| --- | --- |
| `schema_version` | Always 1 |
| `external_id` | Your name for the shot, 1 to 200 characters. See below |
| `renderer` | `minecraft.flashback`, or `frameport.simulated` for tests. It must match the profile |
| `profile` | Name or ID of a saved profile |
| `inputs.replay` | The Flashback replay |
| `inputs.editor_state` | The Flashback editor state with the camera work |
| `settings.width`, `height` | Even numbers from 2 to 16384. The renderer may allow less |
| `settings.fps` | 1 to 1000 |
| `settings.start_tick`, `end_tick` | The range. The end must be larger than the start |
| `settings.bitrate` | Optional, in bits per second. The profile decides if it is absent |
| `settings.audio` | Whether the video has sound |
| `settings.encoder` | Optional exact encoder name. Without it the profile's encoder policy decides |
| `settings.codec` | Optional: `h264`, `h265`, `av1` or `prores`. The profile decides if it is absent. `prores` needs a `.mov` |
| `settings.supersampling`, `warmup_frames` | Optional. They replace the profile's values for this shot |
| `settings.pass` | Optional. `depth` renders the distance as gray instead of the picture, white from `settings.depth_range` blocks on. The default is 128 |
| `settings.transparent` | Optional. `true` keeps the alpha channel. Needs `prores` and an editor state without sky |
| `settings.camera_track` | Optional. `true` also delivers `NAME.files/camera.json` with position, rotation and field of view of every frame |
| `settings.initial_camera` | Optional `x`, `y`, `z`, `yaw`, `pitch` for the time before the first camera keyframe |
| `output.filename`, `format` | A plain name that ends in `.mp4` or `.mov`, and the same as `format`. No directories |

An unknown field inside `settings`, `inputs` or `output` is an error. An unknown field at the top level gives a warning.

## Ticks and frames

Minecraft runs at 20 ticks per second. The start tick is part of the shot. The end tick is where it stops.

- Duration in seconds: `(end_tick - start_tick) / 20`
- Frames: duration times `fps`, rounded to the nearest whole number

Ticks 400 to 520 at 60 fps are 6 seconds and 360 frames. The finished video may differ by at most 2 frames. Otherwise the shot fails with `OUTPUT_INVALID`. `validate` reports the number as `expected_frames`.

Speed, timelapse and freeze keyframes in the editor state change the length. Half the speed gives twice the frames. That is not an error: the video is checked against Flashback's own total, and the report names the change in `substitutions`. `expected_frames` does not include it.

`validate` cannot see whether the replay is long enough. Flashback finds out when the render starts.

## Input paths

Relative paths start at the manifest's directory, not at your current directory. They may not leave it, also not through a link. Use an absolute path for a file elsewhere. Frameport copies the inputs when you submit, so later changes to the files do not matter.

## external_id

The pair of project and `external_id` identifies a shot. The project is the manifest's directory, or the value of `--project`.

- The same ID with the same content returns the existing job. Nothing is rendered twice.
- The same ID with other content fails with `EXTERNAL_ID_CONFLICT`. The input files and the profile's revision count as content.
- If you move the manifests to another directory, pass the same `--project NAME` in both places. Otherwise the shots count as new.

## Batch

```json
{
  "schema_version": 1,
  "external_id": "intro-sequence-v2",
  "shots": []
}
```

`shots` holds complete shots, at least one. All of them use the same profile. Each `external_id` and each `filename` must be unique in the batch. [batch.json](../assets/example/batch.json) is a complete example.

A batch is accepted as a whole or not at all. Its shots then succeed or fail one by one.

## Extensions

`extensions` passes named extra data to a renderer:

```json
{
  "extensions": {
    "com.example.actors": {
      "version": 1,
      "required": false,
      "data": {}
    }
  }
}
```

Only use an extension that the worker lists under `renderers[].extensions` in `capabilities`. If the worker does not have it, a required one fails with `UNSUPPORTED_EXTENSION`. An optional one is left out, with a warning.

### Scenes

`dev.frameport.scene` lets a mod in the profile add people, props and blocks to a Flashback shot:

```json
{
  "extensions": {
    "dev.frameport.scene": {
      "version": 1,
      "required": true,
      "data": {
        "provider": "com.example.staging",
        "provider_api": 1,
        "options": { "actor_speed": 0.85 }
      },
      "assets": {
        "cast": "shot-003/cast.tsv",
        "skin_0": "shot-003/skins/0.png"
      }
    }
  }
}
```

- Set `required` to `true`. Otherwise a worker without scenes renders the shot without them.
- The mod decides which options and asset names it understands. Its files must refer to each other by asset name, never by path.
- Give every shot its own copy of the files before you submit. Submitting stores them, so later changes do not matter.
- `validate` says whether a mod in the profile offers the provider. Whether it accepts the shot only shows in the game. A scene that fails gives `RENDER_FAILED` with a message of the mod, and never a video without the scene.
- The report has a `scene` with counts and warnings. Read the warnings.

## Failure cases

An odd width and a missing replay:

```sh
frameport validate shot.json --json
```

```json
{"errors":[{"code":"INVALID_MANIFEST","message":"width must be an even number from 2 to 16384.","retryable":false,"stage":"preflight"},{"code":"INPUT_MISSING","message":"Input 'replay' was not found. Check its path in the manifest.","retryable":false,"stage":"preflight"}],"expected_frames":90,"unverified":["The profile exists and works on the worker.","The worker's permissions, dependencies and free space.","The replay covers the requested ticks.","How much has to be transferred.","Output collisions, because --output was not given."],"valid":false,"warnings":[]}
```

The exit code is 3. All problems are listed at once. Without `--worker`, much stays unchecked.
