# Updates

Frameport updates itself on macOS and Windows. Every update must be signed with Frameport's own update keys. Once a platform has a signing identity, the operating system must trust the update too. This page explains both checks, how to rotate the keys and what to do when something goes wrong.

The code is in `crates/update`.

## What a check sends

A check is a few plain HTTPS GET requests for static files. The server sees:

- your IP address
- the file names requested, for example `timestamp.json`
- the text `Frameport` as the user agent

A check does not send your version, operating system, channel, device name or any identifier. No cookies are kept. All decisions happen on your machine.

If an update fits, Frameport downloads one file. Its name contains the version and platform, so the download itself reveals those. A download host may redirect to another HTTPS address.

Builds without a trust root and update address never contact anyone. The updater reports "not configured". Development builds work this way.

## Trust model

Frameport uses [The Update Framework](https://theupdateframework.io/) (TUF) through the `tough` crate.

| Check | What it stops |
| --- | --- |
| Root metadata is compiled into the app. A newer root needs signatures from the old and the new root keys | A hijacked server or DNS entry |
| Every metadata file is signed, versioned and expires | Forged or stale information |
| The app stores the highest root, timestamp, snapshot and targets versions it has seen | Replays of old metadata |
| The app stores the newest release each channel has offered | A newly signed offer of an older release |
| Size and SHA-256 of the download are signed | Changed or endless downloads |
| Version, channel, OS and architecture are signed with each file | A valid file offered to the wrong user |
| The payload has a platform signature from one expected publisher, where platform signing is on | A stolen update key on its own |

The platform check needs to know who to expect:

- **macOS:** `codesign` must accept the bundle as Developer ID code from the pinned team, and `spctl` must accept it. This covers notarization.
- **Windows:** WinVerifyTrust must accept the installer, with revocation checks, and the certificate's common name must match the pinned publisher.

### While platform signing is off

`packaging/release.env` turns platform signing on or off for each system. It is off on both today, because the project has no signing identity yet.

- Updates still work, with one click. All other checks in the table apply. On macOS the bundle's own seal must also be intact.
- Someone who steals the targets key and the online key could sign a bad update. Platform signing would stop that.
- The app says in its settings that it has no publisher signature.
- The first installation shows a warning from macOS or Windows. Later updates do not go through a browser, so they do not.
- macOS ties saved keys to the signature of an app. It can ask for permission to use the device key after an update.

Turn it on once, and leave it on. Builds with an expected publisher refuse every update without its signature. Unsigned builds accept the first signed one, so users can move over normally.

A build that names neither a publisher nor `off` refuses to install anything.

### Why `tough`

- `tough` is a maintained Rust TUF client. It handles root rotation, expiry and rollback, and it can also create repositories. The tests use that.
- `tuf` (rust-tuf) has very few users and rare releases.
- `sigstore-tuf` is a good client, but it cannot create repositories and is shaped around Sigstore.
- Sparkle and WinSparkle each cover one platform and do not implement TUF. Two feeds would need two trust models.

Two gaps in `tough` are closed in `crates/update`:

- It starts from the pinned root on every run. After a key rotation it forgets the versions it saw before. The updater keeps its own record of them.
- It cannot resume a download in a later run. The updater fetches the payload itself and checks it against the signed size and digest.

## Channels

Stable users only see targets marked `stable` whose version has no prerelease part. Beta users see beta and stable targets and get the newest. Switching from beta to stable never downgrades. You stay on the beta until a newer stable release appears.

## From check to installation

1. **Check.** Fetch and verify metadata, then pick a release. If the server cannot be reached, the result is "offline" and nothing is shown.
2. **Prepare.** Download next to running work. An interrupted download continues where it stopped. Verify the digest, unpack and verify the platform signature. With automatic updates on, this happens in the background, and a notification says when the update is ready. The signed information expires after some days. Each later check renews it without a new download.
3. **Apply.** Ask the service whether it is idle. Any active render, transfer or pending delivery stops the installation. While it runs, the service accepts no new work.
4. **Back up.** Save the service state and record the installation in `updates/install.json`.
5. **Replace.** On macOS the new bundle is verified again and trades places with the old one in a single step. On Windows the previous program folder is copied and the installer runs without a window.
6. **Confirm.** The new service checks that it can open its state and its local connection. Then it confirms, and the backups are deleted. Only after that does it accept jobs, start renders or answer anyone.

The service does step 6 whenever it starts, no matter who starts it: the app, the `frameport` command or a script. If a start fails, the service starts again at once. After two starts without a confirmation, the third brings back the previous version and its state, and that version continues. The app restarts itself if it belongs to the failed version. That version is then marked as failed. It is not installed again on its own, but you can still ask for it.

A Frameport program from another place, such as a development build, does not take part in the check.

A crash at any point is safe. The next start reads the record and finishes or undoes the step.

If you install a version by hand over a running one, the old service notices the new file. It finishes the active shots and then continues as the new version.

Limits:

- A service that ends before it reaches the check cannot run it. The app then brings the previous version back. An app that does not start either cannot do that, so the user must reinstall.
- The check ends with the confirmation. A problem that shows up later, for example during a render, does not bring the previous version back.
- After a rollback on Windows, the list of installed apps still shows the newer version number.
- Frameport must be allowed to write to its folder. On macOS, move the app to Applications first. On Windows, the installer must be a per-user installer.

## Files

Everything is below `updates/` in the data directory.

| Path | Content |
| --- | --- |
| `state.json` | Last check, deferral, highest versions seen, failed version |
| `metadata/` | Last verified TUF metadata |
| `downloads/` | The current payload, partial or complete |
| `staged/` | The unpacked macOS bundle |
| `install.json`, `rollback/` | The installation in progress and its backups |

On macOS a hidden `.frameport-update` folder exists next to the app until the new version confirms.

## Build settings

Set these when compiling a release.

| Variable | Meaning |
| --- | --- |
| `FRAMEPORT_UPDATE_ROOT` | Path of the pinned `root.json`, relative to the repository root. The build fails if it cannot be read |
| `FRAMEPORT_UPDATE_URL` | HTTPS base address. Metadata is in `metadata/`, payloads in `targets/` |
| `FRAMEPORT_UPDATE_TARGETS_URL` | Optional address of the payloads. `{version}` is replaced, for example `https://example.org/download/v{version}/` |
| `FRAMEPORT_MACOS_TEAM_ID` | Ten-character Apple team identifier |
| `FRAMEPORT_WINDOWS_PUBLISHER` | Common name on the Windows certificate |

None of these is secret. Private keys never belong in the repository or in a build.

## Publishing format

Use consistent snapshots. A payload is then stored as `<sha256>.<file name>`. File names must be valid on macOS and Windows and contain no folders.

Each target needs this `custom` object:

```json
{
  "version": "1.3.0-beta.1",
  "channel": "beta",
  "os": "macos",
  "arch": "aarch64",
  "release_notes_url": "https://example.org/notes"
}
```

`channel` is `stable` or `beta`. `os` is `macos` or `windows`. `arch` is `aarch64` or `x86_64`. `release_notes_url` is optional. A target with missing or wrong fields is ignored.

- The macOS payload is a zip with exactly one `.app`, made with `ditto -c -k --keepParent Frameport.app`. Sign, notarize and staple the app first.
- The Windows payload is the signed installer.

`packaging/tool` creates the keys and signs the feed. Other tools must write the `custom` fields too, for example with `tough::editor::RepositoryEditor`, as the tests in `crates/update/tests` do.

Publish payloads first, then the numbered metadata files and `timestamp.json` last. Keep the newest release of each channel listed. Raise the metadata version every time.

## Keys

| Role | Where it lives | Suggested expiry |
| --- | --- | --- |
| Root | Offline, several keys with a threshold of at least two | One year |
| Targets | Protected release environment | Three months |
| Snapshot, timestamp | Release automation | One to two weeks |

Metadata must be signed again before it expires, even without a release. When it expires, checks fail with a clear message, and the installed app keeps working.

### Rotate keys

1. Copy the newest root to the next version number, for example from `4.root.json` to `5.root.json`.
2. Raise its version, replace the keys and set a new expiry.
3. Sign it with enough of the **old** root keys and enough of the **new** ones.
4. Sign targets, snapshot and timestamp with the new keys.
5. Publish `5.root.json` with the others. Keep every earlier numbered root online, because old installations follow them one by one.
6. Pin the new root in the next build.

### Recover from a stolen key

- **Timestamp, snapshot or targets key:** rotate it with the offline root keys as above. New timestamp or snapshot keys reset the stored metadata versions. A new targets key resets the stored release versions. A thief therefore cannot block updates for good with a huge version number. Where platform signing is on, the attacker still needed that signature to install anything. Where it is off, treat every release since the theft as suspect and tell users.
- **Some root keys, below the threshold:** rotate them out with the remaining ones.
- **Enough root keys to reach the threshold:** the chain of trust is lost. Publish a new installer with a new pinned root and a new update address, and ask users to install it by hand. Revoke the platform certificate if it is affected too.
- **Lost root keys:** same as above. No new root can be signed.

### Fix a bad release

Publish a newer patch version. Do not offer an older one, because every client refuses it.

## When a check fails

| Message | What to do |
| --- | --- |
| The signed information has expired | Check the date of the computer. Otherwise the publisher has to sign again |
| The clock is behind the last check | Correct the date. If the date was wrong during the last check and is right now, delete `updates/metadata/latest_known_time.json` |
| Older information than before | The server or a cache served old files. Try again later. If it stays, report it |
| Not correctly signed | Do not install anything by hand from the same place. Report it |
