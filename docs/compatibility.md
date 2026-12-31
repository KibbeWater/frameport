# Compatibility

This page separates three things: what is required, what was tested, and what nobody has tried. Treat everything that is not under "tested" as unknown.

## Required versions

| Part | Version | Enforced |
| --- | --- | --- |
| Minecraft | 26.3 | yes |
| Fabric Loader | 0.19.5 or newer | yes |
| Java for the game | 25 | yes |
| Flashback | 0.43.6 to 0.50.0 | yes |
| Iris, for shaders | a release that works with your Flashback | through the mods' own dependency rules |
| Launcher installation | Prism Launcher or the official launcher | yes |
| Rust, to build | 1.101.0, chosen by `rust-toolchain.toml` | yes |
| Python, for the client | 3.10 or newer | yes |

Flashback has no public interface for exports. The bridge mod hooks into its classes. So it refuses versions outside this range, also newer ones.

## Platforms

| Platform | State |
| --- | --- |
| macOS on Apple silicon | Built. Automated tests ran here |
| macOS on Intel | Not tested |
| Windows on x86-64 | Built. Automated tests ran here |
| Windows on ARM | Not tested |
| Linux | Not supported. Keys and signatures have no Linux implementation |

## What was tested

### Without the game

With the simulated renderer, by automated tests on macOS with Apple silicon and on Windows x86-64:

| Function | Tested |
| --- | --- |
| Validate, submit, watch, cancel, retry | yes |
| Batches, also with mixed results | yes |
| Restart of the service during a render | yes |
| Pairing, permissions, approvals, revoking | yes, between two services over the loopback address |
| Remote render with return of the files | yes, in the same way |
| A network of three or four computers: joining through one member, removing on one member, shots to the next free worker, moving a shot that a worker refuses | yes, between services over the loopback address |
| Skill for Codex and Claude Code | Installation and every command of its example. Not a run with an agent |
| MCP server | Protocol and tools with a plain client. Not with every agent |

### In the real game

The workflow [Game](../.github/workflows/game.yml) starts Minecraft 26.3 with Flashback 0.50.0 on Windows, without a graphics card. It records a small replay, renders a batch from it and [measures the pictures](../bridge/game-test/run.py). It runs whenever the bridge or the renderer changes.

| Function | Tested |
| --- | --- |
| Replay to finished file: H.264 in MP4, ProRes in MOV | yes |
| Frame count and start at a tick other than 0 | yes, exact for 40 ticks at 15 and 60 fps |
| [Scenes](scenes.md): complete from the first frame, two different ones from the same replay, nothing left in the plain shot after them | yes |
| Same pose at the same moment at 15 and 60 fps, animation at another speed | yes |
| Recorded people kept or hidden, animals untouched | yes |
| A scene that cannot be staged fails the shot | yes |
| Shadows of staged figures with Iris | yes, with a small shader pack made for the test |
| Transparent background, depth pass, camera track | yes |
| No visible game window, and the same video as with one | yes |
| A [second game](cli.md#the-next-shot) that loads the next shot, and the same video as without one | yes, with `spare_game` set to `on` |

By hand, with macOS on Apple silicon as controller and a Windows 11 computer with an NVIDIA card as worker, in one local network, with versions from shortly before 1.0.0:

| Function | Tested |
| --- | --- |
| Pairing, approval of mods, transfer, return of the files | yes |
| H.264 with `h264_nvenc` at 1920 × 1080 and 60 fps, and with `libopenh264` | yes |
| Sodium, Iris, and Complementary Reimagined patched by Euphoria Patches on the worker | yes |
| Scenes, ProRes, depth and camera tracks | not yet on this pair |

## Not verified

The internet pairing trial has a separate [test summary](coordinator.md). A complete render across two independent internet connections has not been verified.

- **Scenes together with a large shader pack on a graphics card.** Both were tested, but apart from each other. Render a short shot first.
- **A second game on a graphics card.** The measurements that `spare_game` needs for `automatic`, and how much time it saves.
- **The same frames as an export by hand in Flashback.** [Manifest](manifest.md#ticks-and-frames) has the rule that Frameport uses. An export by hand can have one frame more at the end.
- **The same picture on different computers.** Graphics cards, drivers and shaders can differ.
- **Hardware encoders other than `h264_nvenc`.** HEVC and AV1 with NVENC, and the encoders of AMD, Intel and Apple.
- **Minecraft on macOS as a worker.** The program and the bridge have tests there, but no automated render.
- **Flashback Turbo.** [Profiles](profiles.md#other-mods-for-flashback) says what it would change.
- **VPN, networks with IPv6 only, or with several interfaces.**
- **Several real computers in one network.** How shots spread over workers with different graphics cards.
- **Updates of real installations.** Automated tests cover installing, updating and going back, with test programs and test keys. The update from 1.0.0 to 1.0.1 is the first real one.

## Between Frameport versions

Two paired devices need a protocol version in common. Otherwise you get `PROTOCOL_MISMATCH`, and one of them has to be updated. `frameport capabilities --json` shows the range of each worker.

`schema_version` in manifests, events and reports is 1. The version changes when an existing field changes its meaning. New fields can appear without that, so ignore fields you do not know.

## Help fill the gaps

If you try an untested combination, an issue with the result helps. Include the versions, the platform, the graphics card, and whether the video was right.
