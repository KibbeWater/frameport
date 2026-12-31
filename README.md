<p align="center">
  <img src="docs/assets/frameport.svg" width="100%" alt="Frameport · Minecraft replay renderer">
</p>

<p align="center">
  <a href="https://github.com/KibbeWater/frameport/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/KibbeWater/frameport?style=flat-square&amp;color=2ba8b5&amp;labelColor=132b3a"></a>
  <a href="https://github.com/KibbeWater/frameport/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/KibbeWater/frameport/actions/workflows/ci.yml/badge.svg?branch=main"></a>
  <a href="https://github.com/KibbeWater/frameport/actions/workflows/game.yml"><img alt="Minecraft render tests" src="https://github.com/KibbeWater/frameport/actions/workflows/game.yml/badge.svg?branch=main"></a>
  <a href="LICENSE"><img alt="MIT license" src="https://img.shields.io/badge/license-MIT-ff9975?style=flat-square&amp;labelColor=132b3a"></a>
</p>

<p align="center">
  <strong>Queue a shot on your laptop. Render it on your PC. Get the footage back in your project.</strong>
</p>

<p align="center">
  <a href="https://github.com/KibbeWater/frameport/releases/latest"><strong>Download Frameport</strong></a> &nbsp;·&nbsp;
  <a href="docs/quickstart.md">Quick start</a> &nbsp;·&nbsp;
  <a href="docs/pairing.md">Pair devices</a> &nbsp;·&nbsp;
  <a href="docs/agents.md">Agent guide</a> &nbsp;·&nbsp;
  <a href="docs/command-reference.md">CLI reference</a>
</p>

Frameport turns Minecraft [Flashback](https://modrinth.com/mod/flashback) replays into video clips. Give it a replay, its saved editor state and a tick range. It renders locally or on the other computers of your network, then checks the video and delivers it alongside a report and log.

Close your terminal or let your agent work on the next cut. The queue keeps running. You can follow each shot from the desktop app, the system tray or a single `watch` command.

Frameport 1.0.3 and newer also support [internet pairing](docs/coordinator.md). Both devices need a direct UDP path. The coordinator only introduces the devices. Your replays and footage travel directly between them.

## Install

Download the [latest release](https://github.com/KibbeWater/frameport/releases/latest) on each computer you want to use. The same app can send jobs, render them or do both.

| Platform | Installer | Setup |
| --- | --- | --- |
| macOS 13+ · Apple silicon | `.dmg` | Drag Frameport to Applications and [link the CLI](docs/quickstart.md#1-get-frameport). |
| Windows 10 version 1809+ · x64 | `-setup.exe` | Run the installer and add `frameport` to your PATH. |

The release notes cover first-launch warnings. Frameport [verifies updates](docs/updates.md) automatically.

For real footage, the **rendering computer** needs Minecraft 26.3, Java 25, Fabric Loader 0.19.5+, Fabric API and Flashback 0.43.6–0.50.0. Frameport reads your launcher installation and renders in a separate copy.

[Set up Flashback](docs/quickstart.md#real-footage) · [Check compatibility and test coverage](docs/compatibility.md)

## Try a shot without Minecraft

With the CLI on your PATH, run these commands from the repository root. The [simulated renderer](docs/simulated-worker.md) makes a four-second test pattern using the same queue, validation and delivery steps as a real shot.

```sh
frameport settings set simulated_renderer true
frameport profiles save examples/profile.json
frameport submit examples/shot.json --worker local --output ./renders
```

Run the `frameport watch` command printed by `submit`. If the job has already finished, you get the result immediately.

![Frameport watch streams a shot through rendering and validation, then reports the completed MP4 in the renders directory.](docs/assets/watch.svg)

Open **`renders/shot-001-v1.mp4`**. The report and log are already beside it. Frameport writes the video last, so a script watching the folder can open it as soon as it appears.

<details>
<summary><strong>Build the CLI from source</strong></summary>

Install [Rust](https://rustup.rs) and a C/C++ toolchain. In a POSIX shell, run the following before the example above.

```sh
git clone https://github.com/KibbeWater/frameport.git
cd frameport
cargo build --release -p frameport-cli
export PATH="$PWD/target/release:$PATH"
```

For real footage, source builds also need the [Fabric bridge](bridge/README.md). Both installers include it.

</details>

## From replay to timeline

| What you want to do | How Frameport handles it |
| --- | --- |
| **Offload a render** | [Pair your computers](docs/pairing.md) once. Each shot goes to the next free one, which caches shared assets and returns the finished shot directly to your project. |
| **Keep a batch consistent** | Save mods, shaders, resource packs and export settings in a [profile](docs/profiles.md). Queued shots keep their revision even if you change the look later. |
| **Cut a sequence** | Describe [shots and batches](docs/manifest.md) in JSON. Start editing the first clip while the rest render. Resubmitting the same request returns the existing job. |
| **Composite a shot** | Export H.264 in MP4 or ProRes in MOV. Request [alpha or depth passes](docs/manifest.md#passes-for-compositing) and the [camera pose for every frame](docs/manifest.md#camera-track). |
| **Stage a scene** | Add actors, props and sets with your own [Fabric scene mod](docs/scenes.md) while keeping the original replay intact. |

## For agents and scripts

Run this in your **editing project** to install the bundled [skill](skills/frameport/SKILL.md) for Codex and Claude Code.

```sh
frameport skills install
```

The skill includes examples, command references and recovery instructions. An agent can submit a batch, leave and reconnect to the event stream without polling. Each `job.completed` event means the files are checked and ready to use.

```sh
frameport watch --batch BATCH_ID --terminal-only --jsonl
```

Replace `BATCH_ID` with the ID from `submit --json`. The [batch example](examples/agent.sh) saves a cursor after each shot so it can pick up where it left off.

[Agent guide](docs/agents.md) · [MCP server](docs/agents.md#mcp) · [Python client](python/README.md) · [Local API](docs/local-api.md) · [JSON schemas](schemas/)

## Project guides

| Task | Resources |
| --- | --- |
| **Use Frameport** | [Examples](examples/) · [CLI guide](docs/cli.md) · [Jobs and errors](docs/jobs.md) · [Troubleshooting](docs/troubleshooting.md) |
| **Extend it** | [Architecture](docs/architecture.md) · [Extensions](docs/extensions.md) · [Bridge protocol](docs/bridge-protocol.md) |
| **Contribute** | [Build and test](CONTRIBUTING.md) · [Privacy](docs/privacy.md) · [Report a vulnerability privately](SECURITY.md) |

[MIT license](LICENSE) · [Third-party notices](THIRD_PARTY_NOTICES.md)

Frameport is an independent project with no affiliation to Mojang, Microsoft or the authors of Flashback. Minecraft and Flashback are separate downloads.
