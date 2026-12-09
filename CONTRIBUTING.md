# Contributing

Issues and PRs are welcome.

- **The server** is the lightweight, low-complexity alternative to the plugin's Nostr rooms. Keep it small: rooms in memory, nothing stored (but an optional snapshot across a restart), plain HTTP behind the operator's TLS. End-to-end encryption is deliberately out of scope (that's what Nostr rooms are for). Rust (stable, edition 2024) on tokio + axum. Keep dependencies few and pure Rust (no C libraries, so the image cross-compiles cleanly). Before sending a change, run `cargo fmt`, `cargo clippy --all-targets -- -D warnings` and `cargo test` (unit and WebSocket integration tests).
- **Deploy files:** `Dockerfile` (Alpine), `docker-compose.yml`, and the Helm chart in `deploy/helm/stremiosync`. The server is HTTP-only by design; TLS belongs in front of it. When changing env vars, update all three and `docs/server-setup.md`.
- **Never log personal data:** no names, IDs, titles or IP addresses.
- **Changing the wire format?** The protocol is shared with the plugin, which runs the same room logic for Nostr rooms. Bump `PROTO_VERSION` (and the plugin's `PROTO`), update the [protocol doc](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/protocol.md), and change the plugin to match.

If your change affects the plugin, test it with the plugin on a real Stremio Enhanced install.

By contributing, you agree that your contributions are licensed under the [GNU AGPL v3 or later](LICENSE), like the rest of the project.
