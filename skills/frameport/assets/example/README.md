# Example shots for the simulated renderer

The simulated renderer draws a test pattern. It checks the whole path from submission to verified file, without Minecraft.

It is off by default. Turning it on changes the user's settings, so ask first:

```sh
frameport settings set simulated_renderer true
```

Copy this directory into your project. Then run, from the project:

```sh
frameport profiles save example/profile.json
frameport validate example/shot.json --worker local --output ./renders --json
frameport submit example/shot.json --worker local --output ./renders --json
frameport watch JOB_ID --terminal-only --jsonl
```

`JOB_ID` is `jobs[0].id` in the output of `submit`. The video is 540 by 960, 4 seconds long and has 60 frames.

`batch.json` holds three shots. Submit it the same way and use `watch --batch BATCH_ID`.

`replay.zip` and `camera.json` are small made-up files. They are not a real recording. The profile and the shots name the renderer `frameport.simulated`. Real footage needs `minecraft.flashback` and a profile made for it.
