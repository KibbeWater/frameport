# Pairing

Pairing adds a computer to your network. Computers in the network send shots to each other and render them. In Frameport's words, a computer that sends shots has the controller role, and a computer that renders them has the worker role. A computer can have both.

You pair a new computer with one member of the network. It then joins the whole network. Every member trusts it, and it trusts every member. Shots go to the [next free computer](jobs.md#which-computer-renders).

Both need Frameport and a direct UDP path. Use a local network or VPN, or try [internet pairing](coordinator.md). There is no relay. [Compatibility](compatibility.md) says what has been tested.

## Pair two computers

On the computer that will render:

```sh
frameport settings set roles '{"controller":false,"worker":true}'
frameport settings set device_name desktop
frameport devices pair --listen
```

```text
Code: 4699-8562
Expires: 2026-12-27T03:08:52.366Z
Addresses:
  192.0.2.10:47113
On the other device run `frameport devices pair 192.0.2.10:47113 --code 4699-8562`.
```

On the other computer, run the command it shows:

```sh
frameport devices pair 192.0.2.10:47113 --code 4699-8562
frameport workers list
```

```text
Paired with desktop (peer_b0d532d8ef524f79813e91d14e4d84d16f0473024e745c57bbe04f413b624f48). The devices it trusts join this one's network within a minute.
```

The code works once, for 2 minutes. After 3 wrong attempts it is void:

```text
error: The code is wrong. 2 attempts are left. (PAIRING_FAILED)
```

`frameport devices discover` lists devices that are nearby, so that you do not have to type the address. It needs [discovery](privacy.md#discovery) on both sides.

In a script, `frameport workers wait desktop --timeout 60` returns as soon as the worker is connected. If the limit is reached, the exit code is 6. A submission does not need this: a shot waits for its worker.

If the address of the worker changes, discovery finds it again. Without discovery, give the worker a fixed address and set a fixed `listen_port`.

A firewall on the worker has to allow incoming UDP for Frameport.

## Add more computers

Pair each new computer with any member of the network, in the same way. You do not have to pair it with every member.

The members tell each other about the computers they trust. A controller tells a worker when it connects, and then about every 20 seconds. So a new computer can need up to a minute before every member knows it.

`frameport devices list` shows how each device came in, in the `ADDED BY` column. `pairing` means that you paired the device with this computer. Otherwise the column names the member that told this computer about it.

A computer that joins through another member gets the default permissions below. Change them on each worker if you want something else.

A computer that you paired over the [internet](coordinator.md) joins too, but the other members can reach it only through a local network or a VPN. Pair it over the internet with each member that needs it.

Two networks join when a member of each pairs. Every computer of one network then trusts every computer of the other one.

Trust passes from member to member. Any member can add a computer to the whole network. Only pair computers that you control.

## What a paired device may do

The worker decides, separately for each device:

```sh
frameport devices permissions laptop
```

```text
PERMISSION           DECISION
submit_renders       allow
sync_resource_packs  allow
sync_shaders         allow
change_settings      allow
install_mods         ask
```

`allow` needs no question, `ask` waits for your approval on the worker, `deny` refuses. Change them on the worker:

```sh
frameport devices permissions laptop --ask submit_renders --deny install_mods
```

Mods are programs that run with your rights on the worker. That is why they need approval by default. Think twice before you allow them in general.

A paired device can never open files on the worker by path, run commands or change these permissions. It also cannot see the jobs of other devices.

## Approvals

When a device wants something that is set to `ask`, the request waits on the worker. Decide there, in the app or on the command line:

```sh
frameport approvals list
frameport approvals approve APPROVAL_ID
frameport approvals deny APPROVAL_ID
```

```text
APPROVAL           FOR           CONTENT     VERSION  STATED SOURCE               DIGEST                                                               DECISION
appr_bww7ckq5e3bm  install_mods  examplemod  1.0.0    local file example-mod.jar  b3:ddb7bdc2b2296e4774944a85476da50d2c05d7309d923c7570804ce46623aac6  waiting
```

The digest identifies the exact file. Name, version and source are what the other device says about it. Before Frameport uses a mod, it compares the name and version with the JAR. It cannot check the source.

An approval covers exactly what you see, from this device. The same file for another purpose, or under another name, needs a new one. So does another version. A denial covers the file for this purpose under every name.

A job that needs an approval fails with `AUTHORIZATION_REQUIRED`. It does not wait. After you approve, run `frameport jobs retry JOB_ID` on the computer that submitted it. To avoid this for the content of a profile, run `frameport profiles sync` before the first job.

If `submit_renders` is `ask`, every new shot needs an approval, and only submitting it asks for one. `frameport validate` warns about this. A retry of an approved shot does not ask again.

You can change your mind with the same commands. `approvals list --all` shows past decisions.

## Limits for paired devices

| What | Limit |
| --- | --- |
| One input file | 8 GiB |
| All inputs of one job | 16 GiB |
| Content of one profile | 8 GiB |
| Open jobs | 1000 |
| Free space the worker keeps | 2 GiB |

Beyond a limit you get `LIMIT_EXCEEDED` or `INSUFFICIENT_DISK`.

## Remove a computer

```sh
frameport devices revoke laptop
```

```text
Removed laptop from the network.
```

This closes the connection at once. Any member can do it, and it tells the other members. They disconnect the computer too. The removed computer gets `PEER_REVOKED`.

The members remember the removal. A member that still has the computer in its list does not bring it back. To add the computer again, pair it again.

Members tell each other about changes with the time of the change. If two members disagree, the later change wins. If both changed it at the same time, the removal wins. So keep the clocks of your computers correct.
