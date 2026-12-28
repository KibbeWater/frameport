# Bridge protocol

Frameport starts Minecraft with a small Fabric mod, the **bridge**. The bridge drives Flashback inside the game. This page defines how the Rust side (the **host**) and the bridge talk.

Protocol version: **3**. The Rust types live in `crates/render/src/protocol.rs`. The Java code lives in `bridge`.

## Connecting

1. The host listens on `127.0.0.1` with a port chosen by the system.
2. The host writes a connection file that only the current user can read. It starts the game with `-Dframeport.bridge=<absolute path of that file>`.
3. The bridge reads the file, deletes it, and keeps the values in memory.
4. The bridge opens one TCP connection when the client is ready to take a job. That means the title screen is up and OpenGL is usable.
5. The bridge sends `hello`. The host answers with `welcome` or `reject`.

On Windows, the host also passes `-Dframeport.window=hidden` unless the setting `hide_game_window` is off. The bridge then creates the window hidden, keeps it out of full screen and leaves out Flashback's preview.

Frameport adds the bridge JAR with `-Dfabric.addMods`, so nothing is copied into the user's own instance.

If the property is not set, the bridge does nothing. The game then behaves as if the mod were absent.

The connection file is UTF-8 JSON:

```json
{"bridge_version":3,"host":"127.0.0.1","port":51234,"token":"<64 hex digits>"}
```

The token is random for each launch and works once. The host closes a connection with a wrong token without an answer and keeps listening. Never log the token.

The bridge retries a refused connection for up to 30 seconds and then quits the game. After `welcome`, the bridge never reconnects.

## Framing

- Each message is one JSON object on one line, encoded as UTF-8 and ended by `\n`.
- A line is at most 1 MiB, including the newline.
- Every message has a `type`. Names use `snake_case`.
- Ignore unknown fields. Ignore unknown message types after `welcome`.
- Optional fields may be `null` or absent. Both mean the same.
- Flush after each message.

## Rules

- **One job at a time.** The host sends `start` only when no job is active.
- **One export at a time.** Two games may run, each with its own connection. Only one of them has the graphics card. The other one gets `hold` in its `start`.
- **Correlation.** Every job message carries `job_id` and `attempt`. The host drops messages that do not match the active attempt.
- **Acceptance is not success.** Only `completed` means the export worked. The host still checks the file afterwards.
- **One ending.** Each `start` gets exactly one of `completed`, `failed` or `cancelled`. Send nothing for that attempt afterwards.
- **No silent changes.** If the bridge cannot do exactly what was asked, it fails the job. A harmless difference is allowed only if it is listed in `substitutions`.
- **Lost connection.** If the socket closes, the bridge stops the active export, deletes its partial output and quits the game.
- **Threads.** Read the socket and answer `ping` on a network thread. Do game work on the client thread.

## Messages from the bridge

### `hello`

First message on the connection. The host waits for it for 10 seconds after the connection opens.

```json
{"type":"hello","bridge_version":3,"token":"…",
 "versions":{"minecraft":"26.3","loader":"0.19.5","flashback":"0.50.0","iris":"1.11.7","sodium":"0.9.1","bridge":"1.0.1"},
 "encoders":[{"name":"libx264","codec":"h264","hardware":false},
             {"name":"h264_nvenc","codec":"h264","hardware":true}],
 "max_texture_size":16384,
 "scene_providers":[{"provider":"com.example.staging","interface":1,"api":[1],"mod":"example-staging","version":"1.2.0"}]}
```

| Field | Meaning |
| --- | --- |
| `versions` | `minecraft`, `loader`, `flashback` and `bridge` are required. `iris` and `sodium` are `null` when not installed |
| `encoders` | Every video encoder Flashback can use here, best first. `codec` is `h264`, `h265`, `av1` or `prores` |
| `max_texture_size` | `GL_MAX_TEXTURE_SIZE` |
| `scene_providers` | Optional. Loaded mods that can stage [scenes](scenes.md). `interface` is the version of the Java interfaces, `api` lists the versions of the provider's own data format |

### `accepted`

The request was parsed and the bridge will work on it. Send it, or `failed`, within 10 seconds of `start`.

```json
{"type":"accepted","job_id":"job_8421","attempt":1}
```

### `progress`

```json
{"type":"progress","job_id":"job_8421","attempt":1,"phase":"rendering","frames_done":120,"frames_total":240}
```

| `phase` | Meaning | Frame counts |
| --- | --- | --- |
| `loading` | Opening the replay or seeking to the start | `null` |
| `warmup` | Rendering frames that are thrown away | `null` |
| `rendering` | Exporting real frames | Required |
| `finishing` | Closing the encoder and the file | Required |

Send one message when the phase changes. While rendering, send at most 10 per second. In every phase, send one at least every 10 seconds while the client thread is making progress. Do not send it from a timer thread: a frozen game must look frozen. `frames_done` counts exported frames only and never goes down.

### `held`

The answer to `hold` in `start`. The replay is open at the start, the scene is staged, and nothing is drawn. Send it once and wait for `proceed`. While waiting, keep sending `progress` and answering `cancel`.

```json
{"type":"held","job_id":"job_8421","attempt":1}
```

### `completed`

Send this only after the output file is complete, closed and at `output_path`.

```json
{"type":"completed","job_id":"job_8421","attempt":1,"encoder":"libx264","output_bytes":10485760,
 "frames":240,"substitutions":[],"timings":{"load_ms":4200,"held_ms":null,"warmup_ms":900,"export_ms":21000},
 "applied":{"warmup_frames":60,"supersampling":true,"shader_pack":"Example.zip"},
 "scene":{"provider":"com.example.staging","provider_api":1,"mod":"example-staging","mod_version":"1.2.0","assets":5,"setup_ms":830,"blocks":412,"textures":2,"warnings":[]}}
```

`encoder` is the encoder that really ran. `frames` is the number of frames written, which is also Flashback's own total. The host checks the file against it if the editor state has keyframes for speed, timelapse or freeze. Otherwise the rule in `start` applies. `substitutions` holds short sentences. Timings that were not measured are `null`. `held_ms` is the time between `held` and `proceed`, and no other timing contains it.

`applied` is optional and says what the game really used. `shader_pack` is the pack that was drawing, or `null`. `scene` is there if a scene was staged. `blocks` and `textures` count what it changed and loaded.

### `failed`

```json
{"type":"failed","job_id":"job_8421","attempt":1,"code":"REPLAY_LOAD_FAILED","message":"The replay could not be opened."}
```

Delete partial output first. The message is one short sentence without absolute paths.

| `code` | Use it when |
| --- | --- |
| `INVALID_REQUEST` | A field is missing or makes no sense |
| `BUSY` | Another job is active |
| `REPLAY_LOAD_FAILED` | The replay is unreadable or from an unsupported version |
| `EDITOR_STATE_INVALID` | The editor state cannot be read |
| `UNSUPPORTED_SETTING` | The size, rate, codec, tick range or another setting cannot be used |
| `UNSUPPORTED_ENCODER` | The named encoder is not available for the codec |
| `SCENE_UNSUPPORTED` | No loaded mod can stage the scene |
| `SCENE_FAILED` | The mod that stages the scene failed, at any time |
| `ENCODER_FAILED` | The encoder stopped with an error |
| `OUT_OF_DISK` | The output could not be written because the disk is full |
| `EXPORT_FAILED` | Flashback ended the export without a usable file |
| `INTERNAL` | Anything unexpected |

The host treats an unknown code as `INTERNAL`. It keeps the game running after `REPLAY_LOAD_FAILED`, `EDITOR_STATE_INVALID`, `UNSUPPORTED_SETTING`, `UNSUPPORTED_ENCODER` and `SCENE_UNSUPPORTED`. After any other failure it starts a new one for the next job.

### `cancelled`

The export has stopped and partial output is gone.

```json
{"type":"cancelled","job_id":"job_8421","attempt":1}
```

### `log`

A diagnostic line. `level` is `debug`, `info`, `warn` or `error`. `job_id` and `attempt` are optional.

```json
{"type":"log","level":"warn","message":"Shader reload took 9 seconds.","job_id":"job_8421","attempt":1}
```

### `pong`

```json
{"type":"pong","seq":7}
```

## Messages from the host

### `welcome`

The handshake worked. The bridge now waits for `start`.

```json
{"type":"welcome","bridge_version":3}
```

### `reject`

The bridge logs the message, closes the connection and quits the game. `code` is `VERSION_MISMATCH` or `INVALID_HELLO`.

```json
{"type":"reject","code":"VERSION_MISMATCH","message":"This bridge does not match Frameport."}
```

### `start`

Stages and starts one job.

```json
{"type":"start","job_id":"job_8421","attempt":1,
 "replay_path":"/…/replay.zip","replay_digest":"b3:…","editor_state_path":"/…/editor_state.json","output_path":"/…/output.mp4",
 "start_tick":40,"end_tick":120,"width":1080,"height":1920,"fps":60.0,
 "bitrate":32000000,"codec":"h264","encoder":"libx264","audio":true,"supersampling":false,
 "initial_camera":{"x":0.5,"y":80.0,"z":0.5,"yaw":90.0,"pitch":10.0},"warmup_frames":60,
 "transparent":false,"depth_range":null,"shaders":true,"files_path":"/…/files","camera_track":true,
 "scene":{"provider":"com.example.staging","provider_api":1,"options":{"actor_speed":0.85},"assets":{"cast":"/…/cast.tsv"}},
 "hold":false}
```

| Field | Meaning |
| --- | --- |
| `replay_path`, `editor_state_path` | Absolute paths, private to this attempt. The bridge may read and change them |
| `replay_digest` | Two jobs with the same digest have the same replay. The bridge may keep it open between them |
| `output_path` | Absolute path ending in `.mp4` or `.mov`, which decides the container. The folder exists and the file does not. Write the video exactly here |
| `start_tick`, `end_tick` | Replay ticks, 20 per second. The export starts at `start_tick` and lasts `(end_tick - start_tick) / 20` seconds |
| `width`, `height` | Final video size in pixels, always even |
| `fps` | Frames per second. May be fractional. Expected frames are `round(seconds * fps)`, with a tolerance of 2. Keyframes for speed, timelapse or freeze change the number |
| `bitrate` | Video bits per second |
| `codec` | `h264`, `h265`, `av1` or `prores` |
| `encoder` | Exact encoder name from `hello`. Use this one or fail with `UNSUPPORTED_ENCODER` |
| `audio` | Include an AAC track |
| `supersampling` | Render at twice the width and height, then scale down |
| `initial_camera` | Camera pose to use before the first camera keyframe, or `null` |
| `warmup_frames` | Frames to render and throw away first. Zero on a client that is already warm |
| `transparent` | Keep the alpha channel |
| `depth_range` | Draw the distance from the camera instead of the colours, from black at the camera to white at this many blocks. `null` for colours |
| `shaders` | A shader pack has to draw. Fail with `UNSUPPORTED_SETTING` if none does |
| `files_path` | Absolute path of an empty folder. Files in it are delivered together with the video |
| `camera_track` | Write `camera.json` into `files_path`. See [the manifest](manifest.md#camera-track) |
| `hold` | Load everything, send `held` and wait for `proceed` before drawing the first frame |
| `scene` | The scene to stage, or `null`. `assets` maps names to absolute paths. Fail if it cannot be staged. Never export the shot without it |

The editor state belongs to this job only. Always load it again, even when the replay stays open.

### `proceed`

The graphics card is free. Go on with the warm-up and the export. Ignore it for any other job than the one that is held.

```json
{"type":"proceed","job_id":"job_8421","attempt":1}
```

### `cancel`

Stop the job and answer `cancelled`. If that job is not active, ignore the message: its ending was already sent.

```json
{"type":"cancel","job_id":"job_8421","attempt":1}
```

The host kills the game if no ending arrives within 15 seconds.

### `ping`

Answer with `pong` and the same `seq`. The host sends one every 15 seconds and treats 60 seconds without any message as a dead client.

```json
{"type":"ping","seq":7}
```

### `shutdown`

Quit the game normally. The host kills it after 15 seconds.

```json
{"type":"shutdown"}
```

## Without a job

A game that has nothing to do rests between frames, up to 200 ms, so that it does not take the graphics card from another program. A new message ends the rest.

## Timeouts

| Wait | Limit |
| --- | --- |
| Game start until a valid `hello` | 5 minutes |
| `start` until `accepted` or `failed` | 10 seconds |
| Between `progress` messages that match the active attempt | 5 minutes |
| `cancel` until an ending | 15 seconds |
| `shutdown` until the process exits | 15 seconds |

## Changing the protocol

Adding an optional field or a message that can be ignored keeps the version. Anything else raises `BRIDGE_VERSION` in `crates/core`. Host and bridge must have the same version, and both ship in the same release.
