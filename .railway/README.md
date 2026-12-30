# Frameport on Railway

The coordinator builds from the [standalone Rust workspace](../coordinator/) on pushes to main that touch that directory. The Docker build runs the server tests. One replica owns all live introductions. Running a second replica would split that directory.

Use a dedicated project. Link the Railway CLI to its production environment and install the pinned SDK with `npm ci --prefix .railway`. Review `railway config plan` from the repository root before using `railway config apply`. The CLI applies [railway.ts](railway.ts). Git pushes deploy service code, they do not apply infrastructure changes.

Generate a Railway HTTPS domain for the coordinator. It reads `PORT` and `RAILWAY_PUBLIC_DOMAIN` from Railway. A custom hostname can be set with `COORDINATOR_HOST` (DNS name only). Set `ALLOWED_PEERS` on Railway to a comma-separated list of up to 64 trusted Frameport public device IDs and redeploy. An empty list denies all introductions. Device IDs never belong in the repository. The CLI leaves service variables unmanaged.

Use a trusted reverse proxy that replaces X-Real-IP. Never expose the application port directly. Check that the header matches the public client IPv4 address before enrollment. The health endpoint is `/healthz`. Avoid external polling, which prevents sleep.

For local verification run `cargo test --locked --workspace` in the coordinator directory. The tests use isolated keys and loopback. The trial's memory targets and limitations are in the [design](../docs/coordinator.md).
