# Frameport

Frameport renders shots from Minecraft [Flashback](https://modrinth.com/mod/flashback) replays in the background, on this computer or on another one that you own.

You describe a shot in a small JSON file and submit it. Frameport queues it, sends it to a worker, renders it, checks the finished video and puts it next to your project. The render continues when your terminal, script or AI agent goes away.

For an edit that needs more than a finished picture, a shot can also be a ProRes master, a cut-out with alpha or a depth pass, and it can bring the camera of every frame. A Fabric mod of your own can stage [scenes](docs/scenes.md) with people, props and sets that the replay does not have.

```text
$ frameport submit example/shot.json --worker desktop --output ./renders
Submitted
JOB               EXTERNAL ID          STATE   ATTEMPT  WORKER
job_c8tgyvnajcqr  example-shot-001-v1  queued  1        peer_b0d532d8…
Follow it with `frameport watch job_c8tgyvnajcqr`.
```

## Install

Download the installer from the [latest release](https://github.com/KibbeWater/frameport/releases/latest):

- **macOS 13 or newer, Apple silicon:** open the `.dmg` and drag Frameport to Applications.
- **Windows 10 (1809) or newer, x64:** run the `-setup.exe`.

Apple and Microsoft do not know the project, so both systems warn once at the first start. The release notes say how to continue. After that, Frameport updates itself. [Updates](docs/updates.md) explains how those are checked.

## Status

| Part | State |
| --- | --- |
| Queue, idempotent submission, events, delivery | Tested with the simulated renderer, on macOS and Windows |
| Pairing, remote rendering, approvals | Tested between two services on one computer, and by hand from a Mac to a Windows computer |
| Flashback renderer and bridge mod | An automated test renders in the real game on Windows and measures the pictures |
| Scenes, ProRes, transparency, depth, camera tracks | Tested in the same way, without a graphics card |
| Desktop app | Has automated tests on macOS and Windows |
| Installers and automatic updates | Tested by automated installations and test feeds |

[Compatibility](docs/compatibility.md) says exactly what was tested.

## Quick start from source

You need [Rust](https://rustup.rs) and a C compiler. You do not need Minecraft for this. The simulated renderer draws a test pattern.

```sh
git clone https://github.com/KibbeWater/frameport.git
cd frameport
cargo build --release -p frameport-cli
export PATH="$PWD/target/release:$PATH"

cd examples
frameport settings set simulated_renderer true
frameport profiles save profile.json
frameport submit shot.json --worker local --output ./renders
frameport watch JOB_ID
```

Take `JOB_ID` from the output of `submit`. [The quick start](docs/quickstart.md) explains each step and continues with real footage.

## For AI agents

```sh
frameport skills install
```

This installs a skill for Codex and Claude Code into the current project. An agent can then submit shots, work on something else and use each video when it is ready. There is also an [MCP server](docs/agents.md#mcp).

## Documentation

| Page | Content |
| --- | --- |
| [Quick start](docs/quickstart.md) | To the first video |
| [Command line](docs/cli.md) | How the commands fit together. [Every command and flag](docs/command-reference.md) |
| [Agents](docs/agents.md) | Skill, MCP, scripts and Python |
| [Manifest](docs/manifest.md) | Shots, batches, ticks and frames |
| [Scenes](docs/scenes.md) | Add people, props and sets with a mod of your own |
| [Extensions](docs/extensions.md) | Extra data for a renderer |
| [Jobs and errors](docs/jobs.md) | States, retries, error codes |
| [Profiles](docs/profiles.md) | Mods, shaders, game settings and export settings |
| [Pairing](docs/pairing.md) | Use another computer as a worker |
| [Security and privacy](docs/privacy.md) | What is sent, to whom and when |
| [Simulated worker](docs/simulated-worker.md) | Test without Minecraft |
| [Troubleshooting](docs/troubleshooting.md) | Common problems |
| [Compatibility](docs/compatibility.md) | Versions and what was tested |
| [Local API](docs/local-api.md) | For programs that talk to the service directly |
| [Architecture](docs/architecture.md) | How the code is organized |
| [Bridge protocol](docs/bridge-protocol.md), [updates](docs/updates.md) | Design details |

## Contributing and security

[CONTRIBUTING.md](CONTRIBUTING.md) explains how to build and test. Report a vulnerability as [SECURITY.md](SECURITY.md) describes, not in a public issue.

## Licence

[MIT](LICENSE). [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) lists the packages in the programs.

Frameport is not affiliated with Mojang, Microsoft or the authors of Flashback. It contains neither Minecraft nor Flashback. You need your own copies.
