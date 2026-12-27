# Examples

These run without Minecraft, a GPU or a second computer. They use the simulated renderer, which makes playable test footage.

Set up once, in this directory:

```sh
frameport settings set simulated_renderer true
frameport profiles save profile.json
```

| File | Shows |
| --- | --- |
| `shot.json` | One shot |
| `batch.json` | Three shots that share a profile |
| `profile.json` | A profile for the simulated renderer |
| `render.sh` | Check a shot, render it and use the files |
| `agent.sh` | Submit a batch, leave, and come back for each finished shot |
| `scene.py` | Writes a small [scene](../docs/scenes.md) for real footage |
| `make_fixtures.py` | Writes the synthetic files in `assets/` |

## One shot

```sh
./render.sh shot.json ./renders
```

It prints the paths of the video and its report. Running it again returns the same files and renders nothing.

## An agent

```sh
./agent.sh submit batch.json ./renders
./agent.sh collect
```

`submit` returns as soon as the batch is recorded. `collect` prints each shot when its files are ready. Stop it whenever you like and run it again. It goes on after the last shot it handled.

An agent that lost its notes can still find a shot:

```sh
./agent.sh find example-sequence-shot-002-v1
```

The scripts need a POSIX shell and `jq`. Neither asks for the state in a loop. They read one event stream.

## On a paired worker

Give the worker's name as the last argument, for example `./render.sh shot.json ./renders desktop`. `frameport workers list` shows the names. The worker needs `simulated_renderer` too.

## Real footage

Real shots use the renderer `minecraft.flashback`, a profile from `frameport profiles create --preset cinematic`, and a replay and editor state saved by Flashback. The files in `assets/` are not real recordings.

`scene.py` adds a walking figure to such a shot. The profile needs the mod `frameport-example-scene-VERSION.jar` from the release.
