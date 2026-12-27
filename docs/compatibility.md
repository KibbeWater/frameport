# Compatibility

This page separates three things: what is required, what was tested, and what nobody has tried. Treat everything that is not under "tested" as unknown.

## Required versions

| Part | Version | Enforced |
| --- | --- | --- |
| Minecraft | 26.3 | yes |
| Fabric Loader | 0.19.5 or newer | yes |
| Java for the game | 25 | yes |
| Flashback | exactly 0.50.0 | yes |
| Iris, for shaders | a release that works with Flashback 0.50.0 | through the mods' own dependency rules |
| Launcher installation | Prism Launcher or the official launcher | yes |
| Rust, to build | 1.101.0, chosen by `rust-toolchain.toml` | yes |
| Python, for the client | 3.10 or newer | yes |

Flashback has no public interface for exports. The bridge mod hooks into its classes. So it refuses any other Flashback version, also a newer one.

## Platforms

| Platform | State |
| --- | --- |
| macOS on Apple silicon | Built. Automated tests ran here |
| macOS on Intel | Not tested |
| Windows on x86-64 | Built. Automated tests ran here |
| Windows on ARM | Not tested |
| Linux | Not supported. Keys and signatures have no Linux implementation |

## What was tested

With the simulated renderer, by automated tests on macOS with Apple silicon and on Windows x86-64:

| Function | Tested |
| --- | --- |
| Validate, submit, watch, cancel, retry | yes |
| Batches, also with mixed results | yes |
| Restart of the service during a render | yes |
| Pairing, permissions, approvals, revoking | yes, between two services over the loopback address |
| Remote render with return of the files | yes, in the same way |
| Skill for Codex and Claude Code | Installation and every command of its example. Not a run with an agent |
| MCP server | Protocol and tools with a plain client. Not with every agent |

The Flashback part:

| Function | Tested |
| --- | --- |
| Finding a launcher installation and building the start command | Against made-up installations |
| Protocol between Frameport and the bridge | On both sides, each against a stand-in for the other |
| Hooks of the bridge into Minecraft and Flashback | The changed classes load. The game does not start |
| A real render from replay to MP4 | **No automated test. Not verified** |

## Not verified

- **Frame parity.** Whether a video has the same frames as an export made by hand in Flashback, in particular at the start and end tick. [Manifest](manifest.md#ticks-and-frames) has the rule that Frameport uses.
- **The same picture on different computers.** Graphics cards, drivers and shaders can differ.
- **Hardware encoders.** The profile can ask for one. No combination has been tested.
- **Shaders and mods.** No list of working combinations exists yet.
- **Two real computers**, in a local network or through a VPN. This includes macOS as controller with Windows as worker.
- **Networks with IPv6 only, or with several interfaces.**
- **Updates of real installations.** Automated tests cover installing, updating and going back, with test programs and test keys. Version 1.0.0 is the first release, so there was nothing to update from.

## Between Frameport versions

Two paired devices need a protocol version in common. Otherwise you get `PROTOCOL_MISMATCH`, and one of them has to be updated. `frameport capabilities --json` shows the range of each worker.

`schema_version` in manifests, events and reports is 1. The version changes when an existing field changes its meaning. New fields can appear without that, so ignore fields you do not know.

## Help fill the gaps

If you try an untested combination, an issue with the result helps. Include the versions, the platform, the graphics card, and whether the video was right.
