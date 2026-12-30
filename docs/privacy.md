# Security and privacy

Frameport has no accounts or client telemetry. The optional [internet pairing trial](coordinator.md) uses a hosted coordinator. This page lists what leaves your computer and how the parts are protected.

## What is sent

| When | To whom | What |
| --- | --- | --- |
| Discovery is on and Frameport uses the network | Everyone in the local network | A random name, the port, the addresses and the protocol versions |
| You pair a device | That device | Device name, roles and public certificate |
| You use internet pairing | Selected coordinator and its hosting provider | Public IP, device ID, public key, challenge response, invitation ID, UDP port, timing and which devices request contact |
| Both devices agree to an introduction | Cloudflare STUN | Public IP and UDP port, request timing and a random transaction ID |
| You render on a paired worker | That worker | The shot, its input files, the profile and its files |
| A paired device is connected | That device | Platform, Frameport version, free space, renderers, permissions, progress, reports and logs |
| You use `frameport catalog` | Modrinth | The search text or project IDs, and the Minecraft version |
| An official build checks for updates | The update server | Requests for static files |

Nothing else. Development builds, and that means every build at the moment, never check for updates.

As with any connection, the other side sees your IP address.

Minecraft and mods are programs of their own. Frameport starts the game in an offline session without your account. It cannot control what a mod sends.

## Network use

Frameport opens a UDP port only if the computer has the worker role, has a paired device, or if you start pairing or a search. Otherwise it does not use the local network.

### Discovery

Discovery uses mDNS on UDP port 5353, under the name `_frameport._udp.local.`. An announcement contains:

- a random instance name and a random host name, both new at each start
- the port and the local addresses
- the lowest and highest protocol version, as `min` and `max`

It contains no device name, user name, operating system or key. Others in the network can still see that a computer with this address runs Frameport.

```sh
frameport settings set discovery false
```

Then Frameport neither announces itself nor searches. Pairing by address still works.

### Between paired devices

Internet pairing is off by default. When enabled, it applies only to devices paired by invitation on the selected coordinator. The default service runs on Railway. Workers keep one secure WebSocket open while available. Controllers contact it for invitations, explicit connection requests and pending jobs. Devices send no pairing codes, replays or finished files to the coordinator. Any device can connect to the coordinator, but it only introduces devices that hold a live invitation or are already paired. Routing state is held in memory. Hosting providers may retain connection metadata.

All traffic uses QUIC with TLS 1.3. Both sides show their certificate, and only the certificates from the pairing are accepted.

The pairing code is never sent. Both sides prove that they know it with SPAKE2. The proof covers both certificates and the TLS session, so someone in the middle cannot forward it. Each attempt allows one guess.

The private key of the device is in the macOS Keychain or the Windows Credential Manager. If that store is not available, Frameport reports an error. It does not fall back to a file.

Files are named by their BLAKE3 digest and checked on arrival. Paths on your computer are not sent. File names of inputs, packs and mods are.

### Modrinth

`frameport catalog search` and `frameport catalog resolve` send HTTPS requests to `api.modrinth.com`. `resolve` also downloads from `cdn.modrinth.com`. The user agent is `frameport/` and the version. Nothing else contacts Modrinth, also not a render that uses a mod from there.

### Updates

[Updates](updates.md#what-a-check-sends) describes the check in detail. In short: requests for static files, without a version, identifier or cookie. The name of a downloaded update reveals your platform. The desktop app has a setting to turn automatic checks off.

## On your computer

- **Local API.** Only your user account can connect to it. Programs that run as you can use it without a password.
- **Data directory.** Readable only by you, on macOS through file permissions. It holds the queue, copies of your inputs, profiles and logs.
- **Your Minecraft installation.** Frameport only reads the folder that you name in the `flashback` setting. Renders use a separate copy.
- **Output.** Existing files are never overwritten.

## Logs, reports and support summaries

Before Frameport writes a log line, it removes paths, user names, e-mail addresses, IP addresses, tokens and account IDs. It rather removes too much than too little. Automatic removal can still miss something, so read a log before you publish it.

The report next to a video contains the manifest, including your names for shots and files.

`frameport support preview` prints a summary. You decide whether anyone gets it.

## Content from others

Archives from other devices, from Modrinth and from your own disk get the same checks. Limits on size, count and compression stop archive bombs. Names that lead out of a directory, links and programs inside packs are refused.

A mod that you approve is a program with your rights. Frameport does not put Minecraft in a sandbox.

## What this does not protect against

- Someone who already controls your user account
- A harmful mod that you approve
- A paired device within its permissions. It can use up disk space and computing time

[SECURITY.md](../SECURITY.md) says how to report a vulnerability.
