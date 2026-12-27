# Permissions and approvals

The owner of a worker decides what a paired device may do there. There are five permissions:

| Permission | Allows | Default |
| --- | --- | --- |
| `submit_renders` | Sending shots | `allow` |
| `sync_resource_packs` | Sending resource packs | `allow` |
| `sync_shaders` | Sending shader packs | `allow` |
| `change_settings` | Game and shader settings from a profile | `allow` |
| `install_mods` | Adding mods from a profile | `ask` |

Each one is `allow`, `ask` or `deny`. `frameport capabilities --json` shows the current values for you under `info.permissions`. The local worker allows everything.

Mods are programs. They run with the rights of the worker's user. That is why they need approval.

## When you get AUTHORIZATION_REQUIRED

It appears in one of three places:

- in `errors` of `validate`, with exit code 4
- as the result of `profiles sync`, with exit code 4 and a filled `approvals` list
- as `error.code` in a `job.failed` event, with exit code 9

If `submit_renders` is `ask`, `validate` only gives a warning. Submitting the shot is how to ask. The job then fails with this code until the user has approved it.

Example from `validate`:

```json
{"code":"AUTHORIZATION_REQUIRED","details":{"approvals":[{"digest":"b3:ddb7bdc2b2296e4774944a85476da50d2c05d7309d923c7570804ce46623aac6","label":"examplemod","permission":"install_mods","source":{"kind":"local","label":"example-mod.jar"},"version":"1.0.0"}]},"message":"The worker's user has to approve: examplemod. Sync the profile to ask for it.","retryable":false,"stage":"preflight"}
```

Do this:

1. Stop. Do not remove the mod from the profile, switch the worker or change a permission to avoid the question.
2. If the user wants the content on the worker, run `frameport profiles sync PROFILE --worker NAME --json`. This sends the request to the worker. It does not install anything yet.
3. Tell the user the worker's name, and the permission, label, version and digest from `approvals`.
4. The user approves it on the worker, in the Frameport app or with `frameport approvals list` and `frameport approvals approve APPROVAL_ID`. It cannot be approved from another computer.
5. When the user says that it is done, run `frameport jobs retry JOB_ID` for a job that failed, or validate and submit if nothing was submitted.

If you run on the worker itself, you could approve the request with the same command. Only do that if the user tells you to approve this content.

An approval counts for this exact content, by digest, with this permission, name, version and source, and for this device. If one of them changes, a new approval is needed.

## Other answers

- `PERMISSION_DENIED`: the owner declined this content, or set the permission to `deny`. Trying again gives the same answer.
- `PEER_REVOKED`: the owner ended the pairing. The devices have to be paired again by hand.
- `LIMIT_EXCEEDED`: the worker limits the size and number of jobs. Tell the user which limit the message names.

With `submit_renders` set to `ask`, `validate` reports no problem. The question appears only after you submit.
