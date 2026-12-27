# Security

## Report a vulnerability

Please report it in private, through [GitHub security advisories](https://github.com/KibbeWater/frameport/security/advisories/new). Do not open a public issue.

Useful in a report:

- the version, from `frameport --version`, or the commit
- the operating system
- what an attacker needs, and what they get
- the steps, or a small program, that show the problem

Do not send replays, worlds, account data or private keys. If you add the output of `frameport support preview`, read it first.

## Supported versions

Only the newest release gets fixes. Install the newest version before you report a problem.

## What counts

Examples of problems we want to know about:

- a device that is not paired, or whose access was revoked, can do anything beyond a pairing attempt
- a paired device gets past a permission or an approval, or reads the files of another device
- a manifest, archive or name from another device writes outside Frameport's own directories
- another user of the same computer can use the local API
- an update installs without a valid signature
- logs, support summaries or network messages reveal paths, account data or keys

Known limits, which are not vulnerabilities:

- Programs that run as the same user can use the local API. The operating system does not separate them.
- A mod that you approve runs with your rights on the worker. Frameport does not put Minecraft in a sandbox.
- Someone on the same network can see that a computer runs Frameport while discovery is on.

[Security and privacy](docs/privacy.md) describes the design.
