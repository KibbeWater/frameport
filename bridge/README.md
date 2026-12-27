# Frameport bridge

The bridge is a small Fabric mod. It runs inside Minecraft, opens a Flashback replay and runs one export at a time for Frameport. [The bridge protocol](../docs/bridge-protocol.md) describes how the two talk.

If Frameport did not start the game, the mod changes nothing.

## Versions

| Part | Version |
| --- | --- |
| Minecraft | 26.3 |
| Fabric Loader | 0.19.5 or newer |
| Java | 25 or newer |
| Flashback | 0.43.6 to 0.50.0 |

Flashback has no public API for exports, so the bridge hooks into its classes. The mod refuses to load next to a Flashback version outside this range.

## Build

You need JDK 25 and your own copy of the Flashback 0.50.0 jar.

```sh
cd bridge
FRAMEPORT_FLASHBACK_JAR=/path/to/flashback.jar ./gradlew build
```

The mod is `mod/build/libs/frameport-bridge-<version>.jar`. You can also pass the path as a Gradle property with `-PFRAMEPORT_FLASHBACK_JAR=…`.

Without the Flashback jar, the full build fails. You can still build and test the protocol core, for example in CI:

```sh
./gradlew :core:build
```

## Why the Flashback jar is not here

Flashback's licence reserves all rights. This repository may not contain or publish the jar, its classes or its source. The build only compiles against your local copy. `checkJar` fails the build if the finished mod holds any class that is not part of the bridge.

Do not add the jar, or anything made from it, to a commit.

## Layout

- `core` speaks the protocol and runs each job from `start` to its one ending. It knows nothing about Minecraft or Flashback. The game is behind the `ExportBackend` interface.
- `mod` implements `ExportBackend` with Flashback. It also holds the mixins.

## Tests

- `core` runs against a fake host on a real socket and a fake game.
- `mod` loads the changed Minecraft and Flashback classes through Fabric Loader. This proves that every mixin still finds its target. It does not start the game.

No automated test renders a video. Try a new version in the real game before you rely on it.

## Good to know

- Flashback always renders at least 60 frames that it throws away before the first real one. `warmup_frames` can only raise that number.
- Settings that the protocol does not name use Flashback's defaults for a new installation. The one exception is audio, which is stereo.
- The game's volume settings apply to the exported sound.
- Flashback writes the video inside the game directory first and then moves it. Keep the game directory and the output on the same disk.
