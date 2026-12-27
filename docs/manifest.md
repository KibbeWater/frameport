# Manifest

A manifest describes one shot or one batch. It is a JSON file. `frameport schema shot` and `frameport schema batch` print the exact schemas. They are also in [schemas/](../schemas).

Frameport makes no creative choices. The camera, the tick range and the look come from you, or from the tool that writes the manifest.

## Shot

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

| Field | Rule |
| --- | --- |
| `schema_version` | 1 |
| `external_id` | 1 to 200 printable characters. Your name for the shot |
| `renderer` | `minecraft.flashback` or `frameport.simulated`. The same as in the profile |
| `profile` | Name or ID of a saved [profile](profiles.md) |
| `inputs.replay` | Flashback replay |
| `inputs.editor_state` | Flashback editor state. It holds the camera work |
| `settings.width`, `settings.height` | Even, 2 to 16384. A renderer may allow less |
| `settings.fps` | 1 to 1000 |
| `settings.start_tick`, `settings.end_tick` | The end is larger than the start |
| `settings.audio` | `true` or `false` |
| `settings.bitrate` | Optional. Bits per second. Otherwise the profile's value |
| `settings.encoder` | Optional. An exact encoder name. It is never replaced silently |
| `settings.codec` | Optional. `h264`, `h265`, `av1` or `prores`. Otherwise the profile's value. `prores` needs `mov`, `av1` needs `mp4` |
| `settings.supersampling` | Optional. `true` draws at twice the size and scales down. Otherwise the profile's value |
| `settings.warmup_frames` | Optional, up to 3600. Frames that are drawn and thrown away first. Otherwise the profile's value. Flashback always draws at least 60 |
| `settings.pass` | Optional. `color` or `depth`. See [passes for compositing](#passes-for-compositing) |
| `settings.depth_range` | Optional, 1 to 4096. The distance in blocks at which a depth pass is white. Default 128 |
| `settings.transparent` | Optional. `true` keeps the alpha channel. Needs `prores` |
| `settings.camera_track` | Optional. `true` also delivers the [camera of every frame](#camera-track) |
| `settings.initial_camera` | Optional. `x`, `y`, `z`, `yaw`, `pitch` before the first camera keyframe |
| `output.filename` | A plain file name that ends in `.mp4` or `.mov`, like the format, and is valid on macOS and Windows |
| `output.format` | `mp4` or `mov` |
| `extensions` | Optional. See [extensions](extensions.md) |

An unknown field inside `settings`, `inputs` or `output` is an error. An unknown field at the top level is ignored with a warning. A manifest can be up to 8 MiB.

## Ticks and frames

Minecraft runs at 20 ticks per second.

- The start tick is included. The end tick is the boundary at which the shot stops.
- Duration in seconds is `(end_tick - start_tick) / 20`.
- The frame count is `duration × fps`, rounded to the nearest whole number.

| Ticks | Rate | Duration | Frames |
| --- | --- | --- | --- |
| 40 to 120 | 60 fps | 4 s | 240 |
| 40 to 120 | 15 fps | 4 s | 60 |
| 400 to 520 | 60 fps | 6 s | 360 |

The finished video is measured against this rule. It may differ by up to 2 frames. A larger difference fails the job with `OUTPUT_INVALID`.

Flashback keyframes for speed, timelapse or freeze change the length. Half the speed gives twice the frames. The video is then measured against the total that Flashback reports, and the report lists the change under `substitutions`. `validate` does not read the editor state, so its `expected_frames` leaves this out.

This is Frameport's own rule. The code is in `crates/core/src/manifest.rs`. **Whether it matches Flashback's own export frame for frame has not been verified.** In particular, Flashback may treat the end tick differently by a frame. The tolerance would hide that. If you need an exact cut, check the first and last frame.

The end tick has to exist in the replay. `validate` does not open the replay, so it lists this under `unverified`. The bridge checks it before the export starts.

## Passes for compositing

Everything that you want to add or change later is easier with more than one picture. Submit the same shot several times under different names.

- **Editing master.** `"codec": "prores"` with `"format": "mov"` is nearly lossless and large. Expect tens of megabytes per second at 1080 by 1920 and 60 fps.
- **Cut-out.** `"transparent": true` keeps the alpha channel of a ProRes video. The picture is transparent only where nothing is drawn, so turn off "Render Sky" in the editor state, and also blocks or entities if you only want the rest. Shader packs usually fill the whole picture. Use a profile without one.
- **Depth.** `"pass": "depth"` gives the distance as gray, from black at the camera to white at `depth_range` blocks and beyond. It is linear and measured along the view, not along the ray. An MP4 has 256 steps, so choose the range as small as the shot allows. ProRes has finer ones.

## Camera track

With `"camera_track": true` you get `NAME.files/camera.json`. It has one entry for each frame of the video, so that titles, light or 3D objects can follow the camera:

```json
{
  "version": 1,
  "width": 1080, "height": 1920, "fps": 60, "start_tick": 400,
  "frames": [
    {
      "tick": 400.0,
      "position": [12.5, 71.62, -3.0],
      "rotation": [0.0, 1.0, 0.0, 0.0],
      "yaw": 180.0, "pitch": 0.0, "fov": 70.0
    }
  ],
  "near": 0.05, "far": 512.0
}
```

| Field | Meaning |
| --- | --- |
| `tick` | Replay tick, with a fraction |
| `position` | The eye, in blocks. X is east, Y is up, Z is south |
| `rotation` | Quaternion `x, y, z, w` that turns camera axes into world axes. The camera looks along -Z, its X points right and its Y up. Includes roll |
| `yaw`, `pitch` | Minecraft's own angles in degrees, without roll |
| `fov` | Vertical field of view in degrees |
| `near`, `far` | Distances in blocks at which the game cuts the picture off |

These are the axes of glTF, Blender's camera and three.js.

## Input files

Relative paths start at the directory of the manifest. They must stay inside it, also after following links. An absolute path may point anywhere.

Frameport copies all inputs into its own store when you submit. You can change or delete the originals afterwards.

## Identity

`external_id` makes a submission safe to repeat. It counts within a project. The project is the directory of the manifest, or the value of `--project`.

| You submit | Result |
| --- | --- |
| A new ID | A new job |
| The same ID and the same content | The existing job, with `existing` set to `true` |
| The same ID and other content | `EXTERNAL_ID_CONFLICT`, exit code 13 |

The content is the manifest, the bytes of the input files and the revision of the profile. The paths of the inputs do not matter.

Put a version in the ID and in the filename, such as `-v2`. Count it up when you change something. An existing file is never overwritten.

## Batch

```json
{
  "schema_version": 1,
  "external_id": "intro-sequence-v2",
  "shots": [ … ]
}
```

`shots` holds at least one complete shot. All shots use the same profile. Every `external_id` and every `filename` occurs once, also without its ending. Upper and lower case count as equal in filenames.

A batch is accepted completely or not at all. After that, each shot succeeds or fails by itself. [examples/batch.json](../examples/batch.json) is a complete batch.

## Validate

```sh
frameport validate shot.json
frameport validate shot.json --worker desktop --output ./renders
```

The first form needs no service. It checks the manifest and the input files. The second form also checks the profile, the worker, free space, permissions and files that are in the way.

All problems are reported at once. `unverified` names what could not be checked.
