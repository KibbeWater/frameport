# Quick start

This page takes you to a finished video. The first part uses the simulated renderer. It needs no game and takes a few minutes.

## 1. Get Frameport

Install it from the [latest release](https://github.com/KibbeWater/frameport/releases/latest). The Windows installer can put `frameport` on `PATH`. On macOS, link it yourself:

```sh
sudo mkdir -p /usr/local/bin
sudo ln -s /Applications/Frameport.app/Contents/Helpers/frameport /usr/local/bin/frameport
```

The examples below are in the [`examples`](../examples) folder of the repository.

Or build it from source. You need:

- [Rust](https://rustup.rs). The right version is chosen by `rust-toolchain.toml`
- A C and C++ compiler. On macOS, `xcode-select --install` installs one

```sh
git clone https://github.com/KibbeWater/frameport.git
cd frameport
cargo build --release -p frameport-cli
export PATH="$PWD/target/release:$PATH"
frameport --version
```

```text
frameport 1.0.0
```

## 2. Turn on the simulated renderer

It is off by default, so nobody mistakes a test pattern for footage.

```sh
cd examples
frameport settings set simulated_renderer true
frameport profiles save profile.json
```

```text
Saved example, revision 1.
```

The first command starts the background service. It keeps running.

To try Frameport without touching your normal settings, set `FRAMEPORT_HOME` to an empty directory first. The service then keeps everything there.

## 3. Check the shot

```sh
frameport validate shot.json --worker local --output ./renders
```

```text
Valid
Warnings:
  simulated-h264 is used because the worker has no software encoder.
Not checked:
  Whether the replay covers the requested ticks.
Expected frames: 60
To transfer: 1.9 KiB
```

`local` is this computer.

## 4. Submit it

```sh
frameport submit shot.json --worker local --output ./renders
```

```text
Submitted
JOB               EXTERNAL ID          STATE   ATTEMPT  WORKER
job_8nxk1ggk9kn3  example-shot-001-v1  queued  1        local
Follow it with `frameport watch job_8nxk1ggk9kn3`.
```

The command returns at once. If you run it again, you get the same job. The shot is not rendered twice.

## 5. Wait for the video

```sh
frameport watch job_8nxk1ggk9kn3
```

```text
evt_7  job_8nxk1ggk9kn3 completed renders/shot-001-v1.mp4
```

`renders/` now holds three files: the video, a report with measured values (`.json`) and a log (`.log`). The report is worth a look. It says what was checked.

## Real footage

This path has not been tested from start to finish yet. [Compatibility](compatibility.md) has the details.

You need Minecraft 26.3 with Fabric Loader 0.19.5 or newer, Flashback 0.43.6 to 0.50.0 and Fabric API, installed in Prism Launcher or the official launcher. Start this installation once in its launcher, so that all files are there. Frameport only reads it. It renders in its own copy.

1. The installers contain the bridge mod, so skip this step if you used one. Otherwise build it from your own copy of Flashback. [bridge/README.md](../bridge/README.md) explains how. Put the result next to the `frameport` program, under the name `frameport-bridge.jar`.

2. Tell Frameport where the installation is. Use the instance folder of Prism Launcher, or the game folder of the official launcher:

   ```sh
   frameport settings set flashback '{"source_instance":"/path/to/instance","java_executable":null,"extra_jvm_args":[]}'
   frameport workers list
   ```

   If something is missing, `frameport capabilities --json` lists it under `problems`.

3. Create a profile:

   ```sh
   frameport profiles create --preset cinematic
   ```

   It does not need any mods. Frameport takes Flashback and Fabric API from the installation of step 2. `validate` says so in a warning.

4. Write a manifest with the renderer `minecraft.flashback`, your replay and the editor state that Flashback saved. [Manifest](manifest.md) explains the fields.

5. Validate, submit and watch it as above. Start with a short tick range.

## Next steps

- [Use another computer as the worker](pairing.md)
- [Let an agent do it](agents.md)
- [Stop the service](cli.md#the-service)
