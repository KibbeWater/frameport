# Contributing

Thank you for helping. For a larger change, open an issue first, so that we agree on the direction before you spend time on it.

Report security problems [in private](SECURITY.md).

## Set up

You need [Rust](https://rustup.rs) and a C and C++ compiler. `rust-toolchain.toml` selects the version. macOS and Windows are the supported platforms.

```sh
git clone https://github.com/KibbeWater/frameport.git
cd frameport
cargo build -p frameport-cli
```

[Architecture](docs/architecture.md) explains the crates and the rules that hold between them. Read it before you change how jobs or events work.

| Path | Content |
| --- | --- |
| `crates/` | The service, the command line and their libraries |
| `apps/desktop/` | The desktop app |
| `bridge/` | The Fabric mod. [Its own README](bridge/README.md) |
| `python/` | The Python client. [Its own README](python/README.md) |
| `skills/frameport/` | The agent skill. It is compiled into the program |
| `schemas/`, `docs/command-reference.md` | Generated. Do not edit |
| `examples/` | Files for the simulated renderer |
| `docs/tools/` | Generator of the third-party notices |

## Test

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Use `-p CRATE` while you work on one crate.

Tests must not touch the developer's own data:

- Set `FRAMEPORT_HOME` to a temporary directory.
- Do not start Minecraft or a launcher.
- Do not use the real keychain. Debug builds accept `FRAMEPORT_TEST_ONLY_IDENTITY_FILE` with the path of a key file. It also keeps the service on the loopback address. Release builds refuse it.

By hand, the [simulated renderer](docs/simulated-worker.md) shows a change from the command line to the finished file.

## Generated files

| After a change of | Run |
| --- | --- |
| Types in `crates/core` or the API | `cargo xtask schemas` |
| Commands, flags or their help texts | `cargo xtask docs`, then `cp docs/command-reference.md skills/frameport/references/commands.md` |
| `Cargo.lock` | `python3 docs/tools/third_party_notices.py` |

`cargo xtask schemas --check`, `cargo xtask docs --check` and `python3 docs/tools/third_party_notices.py --check` fail if something is out of date.

A new file in the skill is not always noticed by Cargo. Run `cargo clean -p frameport-cli` once.

## Dependencies

Frameport is MIT licensed. A new dependency must allow distribution in an MIT project. Avoid copyleft licences. If one is needed, say so in the pull request.

Never add Minecraft, Flashback, or files made from them.

## Private data

This repository is public. Do not commit real replays, server names, paths from your home directory, account data or logs of real sessions. Use made-up files. This finds common mistakes:

```sh
cargo xtask privacy-check
```

## Style

- Code: the formatter decides. Comments say why, not what.
- Errors: a stable code, and a message that tells the user what to do. No absolute paths.
- Documentation: plain English and short sentences. Run each command that you document, and paste its real output. Say so when something is not tested.

## Commits

One line in the form of [Conventional Commits](https://www.conventionalcommits.org), without a body:

```text
feat(store): keep events for thirty days
fix(cli): report a closed pipe as success
```

Your contribution is published under the [MIT License](LICENSE).
