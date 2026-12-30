# Scenes

A scene puts things into a shot that the replay does not contain: people, animals, props, a different set. A Fabric mod of yours stages it. Frameport carries the shot's options and files to that mod, calls it at the right moments and cleans up afterwards. It never looks inside the files.

| Who | Does what |
| --- | --- |
| Your tool | Writes the scene files and names them in the manifest |
| Frameport | Opens the replay, seeks, moves the camera, encodes, checks the video, closes the game |
| Your mod, the *provider* | Adds to the picture. Nothing else |

[bridge/example-scene](../bridge/example-scene) is a complete provider in a few small files. It places blocks and draws walking figures with their own skins. Every release has it as `frameport-example-scene-VERSION.jar`. [examples/scene.py](../examples/scene.py) writes a scene and a shot for it.

## In the manifest

A scene is the [extension](extensions.md) `dev.frameport.scene`, version 1.

```json
{
  "extensions": {
    "dev.frameport.scene": {
      "version": 1,
      "required": true,
      "data": {
        "provider": "dev.frameport.example",
        "provider_api": 1,
        "options": { "actor_speed": 0.85, "retain_replay_cast": false }
      },
      "assets": {
        "blocks": "shot-003/blocks.txt",
        "actors": "shot-003/actors.tsv",
        "skin_0": "shot-003/skins/0.png",
        "skin_1": "shot-003/skins/1.png"
      }
    }
  }
}
```

| Field | Meaning |
| --- | --- |
| `required` | Use `true`. Then the shot fails if it cannot be staged. With `false`, a worker without scenes renders the plain replay and `validate` warns |
| `data.provider` | Which provider stages the shot. Lower-case letters, digits, `.`, `_` and `-` |
| `data.provider_api` | Version of the provider's own data format |
| `data.options` | Optional. Any JSON object, up to 64 KiB |
| `assets` | Optional. Up to 256 files with names of your choice, 64 MiB each and 256 MiB together |

`frameport schema scene` prints the schema of `data`.

The names under `assets` are all that the provider sees. Files that refer to each other must use these names, not paths. On the worker, every shot gets its own copies in its own folder. File names there mean nothing, so two shots can use the same ones. Assets follow the same [rules](manifest.md#input-files) as other inputs: they are copied when you submit, hashed, sent once and checked on arrival. They count for the [identity](manifest.md#identity) of the shot. If only a skin or the speed changes, use a new `external_id`.

Scene files are data. Code only comes from mods in the [profile](profiles.md), and the owner of the worker approves those.

## What is checked, and when

| When | Check | Failure |
| --- | --- | --- |
| `validate` and `submit` | The format, the limits, the files. One enabled mod in the profile offers this provider and this version | `INVALID_MANIFEST`, `LIMIT_EXCEEDED`, `INPUT_MISSING`, `UNSUPPORTED_EXTENSION` |
| Before anything is sent | The worker supports scenes. It then lists `"dev.frameport.scene": 1` under the extensions of its renderer in `capabilities` | `UNSUPPORTED_EXTENSION` |
| When the game has started | The mod is loaded and offers the provider | `UNSUPPORTED_EXTENSION` |
| While it is staged and rendered | The provider throws nothing | `RENDER_FAILED`, with the provider's own message |

`validate` cannot start the game. It lists the third and fourth point under `unverified`.

A shot with a required scene never becomes an ordinary video of the replay.

## What you get back

The [report](jobs.md#files) has a `scene` with the provider, its version, the mod, the number of assets, changed blocks and loaded textures, the time that staging took, and the warnings of the provider. `applied` says which shader pack was drawing and which frame rate, codec and encoder were used.

A provider can also write files. They arrive in `NAME.files/` next to the video.

## Write a provider

Compile against `frameport-scene-api-VERSION.jar` from the release, or against `bridge/scene-api`. Do not put these classes into your own jar. The bridge brings them.

```groovy
dependencies {
	minecraft "com.mojang:minecraft:26.3"
	compileOnly files("libs/frameport-scene-api-1.0.4.jar")
}
```

Name the provider in `fabric.mod.json`. Frameport reads this without running the mod:

```json
{
  "entrypoints": { "frameport-scene": ["com.example.staging.Provider"] },
  "custom": {
    "frameport:scene": { "interface": 1, "provider": "com.example.staging", "api": [1] }
  }
}
```

`interface` is the version of Frameport's interfaces. `api` lists the versions of your own format that you can read.

```java
public final class Provider implements SceneProvider {
	@Override
	public Scene open(SceneContext shot) throws Exception {
		double speed = shot.options().get("actor_speed").getAsDouble();
		Identifier skin = shot.textures().load("skin_0");
		shot.blocks().set(new BlockPos(10, 64, -3), Blocks.LANTERN.defaultBlockState());
		return new Scene() {
			@Override
			public void entities(EntityPass pass) {
				double tick = pass.time().shotTick() * speed;
				pass.state().entityRenderStates.add(pose(skin, tick));
			}
		};
	}
}
```

### The order of calls

Everything runs on the client thread.

1. Frameport opens the replay, installs the editor state, seeks to the start tick, puts the camera there and waits for the chunks.
2. `open`. Read the files, place blocks, load textures.
3. `ready`, until it returns `true`. Two minutes at most. The game works through its tasks meanwhile, but the replay stands still.
4. Frameport waits until the changed terrain is built.
5. Warm-up frames. `frame` and `entities` are called for each, always with the time of the first frame.
6. The frames of the video, with `frame` before each one and `entities` for each pass.
7. `close`. Also after a failure or a cancellation.

Then Frameport puts back all blocks and releases all textures of the context. If that fails, or `close` throws, the game is not used again. The next shot starts a new one. After a scene with blocks, the next shot opens its replay again, because the replay may have changed the same blocks unnoticed.

Do not open replays, seek, move the camera, start exports or close the game. A mod that does this by itself, for example because it polls for jobs, must not be in the profile.

### Time

`SceneTime` has everything. It depends only on the shot, never on the computer, the frame rate or the number of warm-up frames.

- `shotTick()` starts at 0 at the start tick of the shot. It has a fraction and counts 20 per second.
- `replayTick()` is `startTick() + shotTick()`.
- `frame()` is the index in the video. `warmup()` is true for frames that are thrown away.

Compute a pose from the time. Do not add something up per call. Then a shot at 15 fps shows the same poses as one at 60 fps.

Flashback's own `ExportJob.getCurrentTickDouble()` also starts at 0 with each shot. A mod that used `getCurrentTickDouble() * speed` can use `shotTick() * speed` and gets the same movement, also if the start tick is not 0.

### Picture and shadows

`entities` is called after the game has collected its entities and before it draws them. With a shader pack that has shadows, it is called a second time for those, with `shadow()` set. Do the same in both. Because the time is the same, picture and shadow agree.

Recorded entities are in the same list. Remove the ones that you want to hide. Particles and block entities are separate and stay. If the editor state turns entities off, the recorded ones are already gone, but yours are drawn.

Mixins of your own mod keep working, for example for details of a player model. `SceneContext.time()` gives them the time of the frame.

### Blocks

`SceneBlocks` changes the client's copy of the world. If the replay changes such a block or loads its chunk again, the scene's block is set again. The replay file does not change.

### Files

`output("stills.png")` returns a path for a file that is delivered with the video. Up to 256 files and 1 GiB per shot. The names consist of lower-case letters, digits, `.`, `_` and `-`.

This also works for pictures that only the game can draw, such as chat messages in Minecraft's own font. Draw them into a texture of your own during `open`, write the PNG and leave the main picture alone. Never send chat for this. Frameport has no ready-made function, and nobody has tried it yet.

## Use it

Import the mod and add it to a copy of a profile. This does not change the original:

```sh
frameport assets import example-staging.jar --kind mod --json > mod.json
frameport profiles show cinematic --json |
  jq --slurpfile mod mod.json '.spec | .name = "staged" | .mods += [$mod[0].entry]' > staged.json
frameport profiles save staged.json
frameport profiles sync staged --worker desktop
```

`sync` ends with exit code 4 until the owner of the worker has [approved](pairing.md#approvals) the mod. Each new version of the jar needs a new approval.

Then it is the usual way:

```sh
frameport validate shot.json --worker desktop --output ./renders
frameport submit shot.json --worker desktop --output ./renders
frameport watch JOB_ID
```

### From files that another tool writes

[python/examples/staged_shot.py](../python/examples/staged_shot.py) is an adapter for scenes that so far were rendered by a game on the same computer. It takes a `cast.tsv` whose first column is the path of a skin, copies the skins, replaces only that column with asset names, and takes the block and actor files along. Every shot gets its own snapshot.

```sh
python staged_shot.py intro-shot-003-v2 --profile staged --worker desktop \
    --provider com.example.staging --replay town.zip --editor-state camera.json \
    --ticks 40 120 --cast run/cast.tsv --set out/shot.mp4.set --actors out/shot.mp4.actors \
    --retain out/shot.mp4.retain --option actor_speed=0.85 --option crowd=true --output renders
```

A script that wrote a job file and started Minecraft can call `stage()` from it instead, with the same editor state, and hand the manifests to `Client.submit_batch`. It no longer starts a game.

## Update a worker

Scenes need Frameport 1.0.0 or newer on both computers. If `capabilities` does not list `dev.frameport.scene` for `minecraft.flashback`, install the current version on the worker. Pairing, settings and approvals stay.

## What was tested

[Compatibility](compatibility.md#what-was-tested) lists it.
