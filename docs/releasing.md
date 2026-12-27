# Releasing

A tag `v1.2.3` starts [`release.yml`](../.github/workflows/release.yml). It builds, signs, tests, publishes and then offers the update. It stops before publishing if anything is missing. You never upload a file by hand.

## Once, before the first release

- [ ] **Decide on platform signing.** `packaging/release.env` has a switch for each system. Both are off: releases then carry only our update signature, automatic updates work, and the release notes explain the warning at the first start. The rest of this item, the environment `signing` and the variables below are only needed for a system that is `on`. Never turn one off again.
  Every signed download shows the identity: your own name for an individual account, the organization's name for an organization. It cannot be hidden or replaced with the project's name. Installed copies only accept updates from this identity.
  - Apple Developer Program: a *Developer ID Application* certificate and an App Store Connect API key for notarization.
  - Azure Artifact Signing: a *Public Trust* certificate profile. Create an app registration whose federated credential is `repo:KibbeWater/frameport:environment:signing`, with the role *Artifact Signing Certificate Profile Signer*. No password is stored.
- [ ] **Create the update keys and prepare GitHub.** Run `packaging/setup-github.sh DIR` with a new folder on an encrypted disk. It creates the keys, the environments below with the update keys in them, Pages, the protection of release tags, immutable releases, private vulnerability reports and the feed schedule. You can run it again. Commit `packaging/updates/root.json`. Keep `root-1.key`, `root-2.key` and `root-3.key` offline and in different places. Two of them are needed to renew the root. If you lose two, installed copies cannot move to new keys.
- [ ] **Know the environments.** The script creates them. The secrets of `signing` are only needed with platform signing, and you add them yourself.

  | Environment | Allowed from | Reviewer | Secrets |
  | --- | --- | --- | --- |
  | `signing` | `main`, tags `v*` | yes | `MACOS_CERTIFICATE` (PKCS#12, base64), `MACOS_CERTIFICATE_PASSWORD`, `MACOS_NOTARY_KEY` (text of the `.p8`), `MACOS_NOTARY_KEY_ID`, `MACOS_NOTARY_ISSUER`, `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID` |
  | `publishing` | `main`, tags `v*` | yes | `TUF_TARGETS_KEY`, `TUF_ONLINE_KEY` |
  | `update-feed` | `main` | no | `TUF_ONLINE_KEY` |
  | `github-pages` | `main`, tags `v*` | no | none |
  | `rehearsal` | `main`, tags `v*` | no | none |

  The TUF secrets are `base64 < targets.key` and `base64 < online.key`.
- [ ] **With platform signing, set the repository variables** `FRAMEPORT_MACOS_TEAM_ID`, `FRAMEPORT_WINDOWS_PUBLISHER` (the common name in the certificate), `ARTIFACT_SIGNING_ENDPOINT`, `ARTIFACT_SIGNING_ACCOUNT` and `ARTIFACT_SIGNING_PROFILE`.
- [ ] **Protect `main`** if you work with pull requests: require the check `passed`. This also blocks direct pushes.
- [ ] **Rehearse without signatures.** Run the workflow *Release* by hand on `main`. Nothing is published. Look at the files in the artifact `release`.
- [ ] **Rehearse the real build.** Run it again with *sign*. Download both packages on computers that have never seen Frameport. Install them, render the example, install again over it, and uninstall.

## Every release

- [ ] Set the version in `Cargo.toml`, `bridge/gradle.properties` and `python/pyproject.toml`, and update the lock files.
- [ ] Write `packaging/notes/VERSION.md`: what changed, compatibility, migrations, known issues.
- [ ] Check that the last run of the workflow *Game* on `main` is green. It renders in the real game, but without a graphics card. So also render a real shot on a computer with one.
- [ ] Merge to `main` and wait for CI on that commit, and for *Game* if it started. `packaging/version.sh vVERSION` must print the version.
- [ ] Rehearse if packaging, signing or dependencies changed.
- [ ] Tag that commit and push the tag. A version such as `1.3.0-beta.1` becomes a prerelease and only reaches the beta channel.
- [ ] Approve `signing` if platform signing is on, then `publishing`. After that the release is public.
- [ ] Update an installed copy of the previous version on both systems.

## If something goes wrong

- **A job failed.** Run the failed jobs again. An unfinished draft is completed. A published release is never changed.
- **The release is bad.** Publish a higher version. Channels never go back, and the workflow refuses to replace files.
- **The update server is late.** The release is public, but apps do not see it yet. Run the failed job `offer` again.

## Between releases

[`refresh-feed.yml`](../.github/workflows/refresh-feed.yml) signs the short-lived metadata twice a week. Without it, apps stop finding updates after two weeks. GitHub turns schedules off after 60 days without activity in the repository, so check that it still runs.

It fails a month before something needs a person:

- **The list of releases**, valid for 90 days: publish a release, or run the workflow by hand with *renew_releases*.
- **The root**, valid for a year: use two offline keys, then commit the file and run the workflow by hand.

  ```sh
  cargo run --locked --manifest-path packaging/tool/Cargo.toml -- feed renew-root \
    packaging/updates/root.json --key DIR/root-1.key --key DIR/root-2.key
  ```

[Updates](updates.md) explains the checks and what to do if a key is stolen.
