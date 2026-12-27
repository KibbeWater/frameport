# Profiles

A profile says how the game looks and how the video is exported: Minecraft version, mods, shader, resource packs, game settings and export settings. Shots name a profile. Workers get exactly what it says.

## Revisions

Each change to a profile makes a new revision with its own digest. A submitted job keeps the revision it started with. Later changes do not affect it.

```sh
frameport profiles list
frameport profiles show example --json
```

```text
NAME     REVISION  MINECRAFT  MODS  EXPORT
example  1         26.3       0     540x960 at 15 fps
preview  1         26.3       0     540x960 at 15 fps
teaser   1         26.3       0     1080x1920 at 60 fps
```

## Create one

```sh
frameport profiles create --preset preview
frameport profiles create --preset cinematic teaser
```

| Preset | Size | Rate | Bitrate |
| --- | --- | --- | --- |
| `preview` | 540 by 960 | 15 fps | 8 Mbit/s |
| `cinematic` | 1080 by 1920 | 60 fps | 32 Mbit/s |

To edit a profile as a file, take `spec` from `profiles show`, change it and save it:

```sh
frameport profiles show teaser --json | jq .spec > teaser.json
frameport profiles save teaser.json
```

A saved file with the same name becomes the next revision. Unchanged content does not. `frameport schema profile` prints the schema.

`frameport profiles delete NAME` deletes a profile that no unfinished job uses.

## Content

| Part | Notes |
| --- | --- |
| `runtime` | Minecraft, Fabric Loader and Java versions, and memory in MiB |
| `mods` | Fabric mods, each with its exact file |
| `shader` | An Iris shader pack, a preset of the pack and changed options |
| `resource_packs` | The first one has the highest priority |
| `game` | Render distance, graphics, clouds, particles and similar settings. An absent value keeps the game's default |
| `export` | Size, rate, bitrate, codec, encoder, audio, warm-up frames, supersampling |
| `config_files` | Text files below `config/`, with plain ASCII names, and `.txt` files in `shaderpacks/` |

The shot decides about size, rate and audio. The profile's values are defaults for tools that write shots.

### Local files

```sh
frameport assets import my-mod.jar --kind mod --json
frameport assets import my-shader.zip --kind shader --json
frameport assets import my-pack --kind resource_pack --json
```

A JAR, a ZIP or an unpacked folder is checked and copied into Frameport's store. For a mod, the output has an `entry` that you put into `mods`.

### Modrinth

```sh
frameport catalog search sodium --kind mod --minecraft 26.3
frameport catalog resolve AANobbMI --minecraft 26.3 --json
frameport catalog search complementary --kind shader --minecraft 26.3
frameport catalog resolve HVnmMxH1 --kind shader --minecraft 26.3 --json
```

`search` lists projects with their licence. `resolve` downloads one release and pins it by digest. For a mod it adds the mods it depends on and prints entries for `mods`. For `--kind shader` or `--kind resource_pack` it prints the same as `assets import`. The `content` goes into `shader` or `resource_packs`. A shader must support Iris. If a pack requires something else, `warnings` names it. These two commands are the only ones that [contact Modrinth](privacy.md#modrinth).

### Euphoria Patches

[Euphoria Patches](https://modrinth.com/mod/euphoria-patches) is a mod that adds effects, presets and options to Complementary shader packs. To use it, put the mod in `mods` and the original Complementary pack in `shader`. The mod patches the pack on the worker when Minecraft starts. Frameport never sends or stores a patched pack.

`preset` and `options` can then name everything the patched pack has:

```sh
frameport catalog resolve 4H6sumDB --minecraft 26.3 --json
frameport profiles shader cinematic --json
frameport profiles shader cinematic --settings "ComplementaryReimagined_r5.10 + EuphoriaPatches_1.11.2.txt" --save
```

`profiles shader` lists the presets and options of a profile's pack, with or without the mod. `--settings` reads a settings file that Iris wrote, from the `shaderpacks` folder of your game. `--save` puts its values into the profile, in place of the preset and options.

Each version of the mod fits one version of Complementary. If the two do not fit, the check of a shot says which one the mod needs. Unless the profile has its own `config/euphoria_patcher/settings.toml`, Frameport turns off the mod's messages in the game and its update check.

In the app, all of this is on the Shader page of a profile.

Your licence to use a mod or shader is between you and its author. Sending a file to your own worker is still a copy.

### Flashback

Flashback is never copied into the store or sent, because its licence reserves all rights. If you import its JAR, Frameport only notes the version in the profile. Flashback must be installed on the worker. The worker takes it from the installation in its `flashback` setting.

A profile does not have to list Flashback or Fabric API. If one is missing from `mods`, the worker copies its installed version into the render's instance. Flashback has to be 0.43.6 to 0.50.0. No approval is needed, because the owner of the worker installed them. If all workers should use the same Fabric API, add it to `mods`.

## Compare and send

```sh
frameport profiles diff example --worker desktop
frameport profiles sync example --worker desktop
```

```text
Ready to render
To transfer: 0 B. Needed on disk: 0 B. Free: 71.6 GiB.
Substitutions:
  simulated-h264 is used because the worker has no software encoder.
```

`diff` changes nothing. It lists missing files, needed approvals, other versions on the worker and replacements. `sync` sends what is missing and asks for approvals.

You do not have to run `sync` before a render. A job sends what it needs. But with mods it helps, because the owner of the worker can approve them before the first job.

With content that needs approval, `sync` ends with exit code 4:

```text
Not ready
To transfer: 247 B. Needed on disk: 494 B. Free: 73.6 GiB.
Needs approval on the worker:
  install_mods: examplemod 1.0.0, local file example-mod.jar, b3:ddb7bdc2b2296e4774944a85476da50d2c05d7309d923c7570804ce46623aac6
```

[Approvals](pairing.md#approvals) says how to go on.

## Isolation

The worker builds a separate game directory for each revision. It never writes to your normal Minecraft installation, and it does not copy your worlds, server list or account.
