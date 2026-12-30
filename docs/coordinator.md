# Internet pairing on Railway

**Private trial, off by default.** The coordinator introduces two enrolled computers. It holds no jobs, videos or pairing codes. The worker must be awake. You still need a working direct UDP path between the devices.

```text
                Railway coordinator
                 /               \
            WSS /                 \ WSS
               /                   \
          Laptop <=== peer QUIC ===> Render PC
             \      jobs and files     /
              \                       /
                STUN during setup
```

## Enroll two devices

Use Frameport 1.0.3 or newer on both computers. A CLI and a service from different releases may not understand the same requests.

1. On each computer run `frameport devices identity`. Give the two public IDs to the coordinator operator. Keep your pairing invitation private.
2. The operator sets `ALLOWED_PEERS` on Railway to those comma-separated IDs and deploys the change. The service denies all devices with an empty list. Enrollment alone never grants worker access.
3. Enable **Internet pairing** under **Settings → Network** on both computers, or use `frameport settings set internet true`. For another operator, set `coordinator_host` to the same lowercase DNS name on both devices first. The default service is `coordinator-production-4ffa073a.up.railway.app`.
4. Enable the worker role on the rendering computer. Select **Internet invitation** and **Copy invitation**. Paste it into the controller's address field and choose **Pair**. From the CLI, run `frameport devices internet --listen` on the worker. Copy the first line. On the controller run `frameport devices internet`, paste the invitation into standard input and press Enter.
5. Check the worker with `frameport workers list`. After a restart, `frameport workers wait NAME --timeout 60` requests a connection. A queued job also triggers reconnection. Try a [simulated render](simulated-worker.md) first.

Use `frameport devices pair --cancel` to withdraw a code. Disable internet pairing to disconnect and stop contacting the coordinator. Local discovery and manual pairing are independent. To end device trust use [revocation](pairing.md#end-a-pairing). Removing enrollment alone cannot stop an existing direct connection.

## What happens during pairing

The worker opens a normal [pairing session](../crates/net/src/pairing.rs). A copyable invitation consists of `fp1-`, a random 128-bit ID, a separator and the existing code. The coordinator gets only the ID. The worker enforces the two-minute expiry, three guesses and single use. Treat the whole invitation as private. Knowing the ID can reveal a public address even without knowing the code.

Clients verify the configured coordinator's TLS certificate and sign a fresh challenge with the device's Ed25519 key. The server derives the same public key ID as Frameport and checks it against its allowlist. It offers an introduction to the worker. On reconnect, the worker also checks its own pairing, role and consent for that server. Existing LAN pairings are never automatically enrolled.

Once the worker accepts, both peers use [Cloudflare STUN](https://developers.cloudflare.com/realtime/turn/) on UDP 3478 from the [same socket as QUIC](../crates/net/src/stun.rs). The client checks that its mapped IPv4 address matches the Railway edge address. The coordinator exchanges only the reported port and the edge-observed IP. The worker sends three small packets to open a return path while the controller dials. The pairing exchange still binds both certificates and the peer TLS session. A coordinator cannot grant trust or change permissions.

Pairing closes its connection. The first job and later reconnects use the trusted peer certificate. Temporary internet addresses stay out of the stored address list. After a network change, the devices can request a new introduction. If the coordinator restarts, workers re-register with backoff. Generate a fresh invitation if an open one was lost. Established peer connections carry on independently.

If introductions fail, check enrollment, host, worker role and outbound WSS on TCP 443. Split VPN routes, IPv6-only networks, two devices with the same public IP, destination-dependent port mappings and blocked UDP can prevent connection. Use LAN or VPN pairing in those cases. A relay is outside this trial.

## Operating the service

[Railway setup and deployment](../.railway/README.md) uses a separate Cargo workspace under [coordinator](../coordinator/). Railway terminates TLS and forwards WebSockets to the Rust server. The [wire types](../coordinator/protocol/src/lib.rs) are shared with the desktop service. Only expose the server behind a trusted proxy that replaces the client IP header. A verified IP cannot prove UDP port ownership on a shared router.

- One Amsterdam replica, one Tokio event loop and a 64 MiB container limit. No database, volume or sidecar. Every restart loses live state.
- At most 64 authenticated sessions, eight concurrent handshakes and 32 pending introductions. Each device has one session, one invitation and up to two attempts. Handshakes get five seconds. Offers and candidate collection get ten seconds each.
- A 2 KiB frame and message ceiling, 2 KiB read buffers, immediate writes, a 4 KiB write limit and two queued replies per socket. Slow readers lose their session. The router scans small bounded lists and sleeps until the next deadline.
- No coordinator polling, scheduled reports or application logs while idle. Available workers ping after 120 seconds of silence. Controllers disconnect after an introduction unless they are also listening. A silent session expires after 180 seconds. With no devices, [Railway Serverless](https://docs.railway.com/deployments/serverless) can sleep after roughly five to ten minutes without outbound traffic. Allow time for cold starts.

See [privacy](privacy.md) before enabling the trial. Never put private keys, live invitations or enrollment lists in the repository.

## Verification

The initial Railway deployment passed its HTTP health check. An external test authenticated 64 temporary identities, exchanged one introduction and received a pong from every socket after two minutes idle. The test enrollment was removed afterwards.

| Workload | Target | Railway sample |
| --- | --- | --- |
| Awake without devices | ≤ 8 MiB | 3.5 MB |
| 64 quiet devices | ≤ 16 MiB | about 4.5 MB |
| Connection setup | ≤ 32 MiB | 7.8 MB peak reported |
| Idle CPU | < 0.01 vCPU | < 0.01 vCPU |

The samples are from Railway's service metrics. Short spikes can fall between samples. These measurements do not establish worst-case memory use. The local suite also exercises 10,000 registration and cleanup cycles. The hosted test used synthetic ports and did not send render data.

Before widening access, repeat with real devices across networks, test sleep and wake, switch networks during a transfer, interrupt the coordinator, and verify recovery without duplicate work. Measure sustained memory after churn and slow readers. If memory rises, inspect retained buffers and lower admission limits before raising the ceiling.
