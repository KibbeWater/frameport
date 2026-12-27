# Simulated worker

The simulated renderer produces real, playable MP4 files with a test pattern and silent audio. It replaces Minecraft and Flashback. Everything else is the real thing: queue, transfer, check, delivery and events.

Use it to try Frameport, to build an integration, or in automated tests.

## Turn it on

```sh
frameport settings set simulated_renderer true
```

`frameport workers list` then shows `frameport.simulated`. For a paired worker, change the setting there.

The profile and the shot must both name the renderer `frameport.simulated`. [examples/](../examples) has working files. The replay and editor state may hold anything, because the renderer does not read them as a recording.

Turn it off with `frameport settings set simulated_renderer false`.

## Separate test data

```sh
export FRAMEPORT_HOME="$(mktemp -d)"
```

All commands in this shell then use their own service, queue and settings. Run `frameport service stop --now` before you delete the directory.

A separate service still uses the network if you turn on the worker role or pair a device.

## Cause a failure

The extension `frameport.simulation` makes a shot fail in a chosen way:

```json
{
  "extensions": {
    "frameport.simulation": {
      "version": 1,
      "data": { "fail_at_stage": "render" }
    }
  }
}
```

| Field in `data` | Effect |
| --- | --- |
| `fail_at_stage` | `prepare` or `render`. A render fails halfway |
| `code` | The error code to use. `RENDER_FAILED` by default |
| `delay_ms_per_frame` | Makes the render slow |
| `crash` | Fails halfway with `RENDERER_CRASHED`, which is retried automatically |
| `corrupt_output` | Reports success but leaves a broken file. The check finds it |
| `wrong_dimensions` | Reports success but renders at half the size. The check finds it |
| `speed` | Not a failure. Renders as if a speed keyframe covered the whole shot. 0.5 doubles the frames |
| `fail_first_attempts` | Limits the failure to this many attempts |

What you should see:

| Data | Result |
| --- | --- |
| `{"fail_at_stage":"render"}` | `job.failed` with `RENDER_FAILED`, exit code 9 |
| `{"crash":true,"fail_first_attempts":1}` | `job.completed` with `"attempt":2`, after a pause of about 5 seconds |
| `{"corrupt_output":true}` | `job.failed` with `OUTPUT_INVALID`, exit code 9 |
| `{"delay_ms_per_frame":60}` | Time to try `jobs cancel` or a timeout |

## Limits

- At most 8192 by 8192 pixels and 1,000,000 frames
- H.264 only. The encoder is called `simulated-h264`
- It proves nothing about Minecraft, Flashback, mods, shaders or speed
