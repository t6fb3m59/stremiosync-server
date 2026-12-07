# StremioSync server

[![CI](https://github.com/t6fb3m59/stremiosync-server/actions/workflows/ci.yml/badge.svg)](https://github.com/t6fb3m59/stremiosync-server/actions/workflows/ci.yml)
[![License: AGPL v3+](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)

A small, self-hosted room server for [StremioSync](https://github.com/t6fb3m59/stremiosync-plugin), the watch-together plugin for Stremio Enhanced.

The plugin works without a server: by default its rooms run through public Nostr relays, end-to-end encrypted. This server is the alternative for people who want their own box with as few moving parts as possible. One container holds any number of rooms, stores nothing by default, and serves plain HTTP and WebSocket on a single port; TLS is provided by whatever you put in front of it.

> Not affiliated with Stremio or Stremio Enhanced.

## Features

- **Rooms by code:** 6-character room codes, an optional server password, shared or host-only playback control, and a host crown that survives a brief disconnect.
- **One authoritative play state per room**, with NTP-style clock checks and scheduled starts, so every player starts at the same moment.
- **Room rules** set by the host: pause when someone drops out, wait for everyone to load, and a maximum time difference.
- **Nothing stored by default:** rooms live in memory and close 10 minutes after they're empty. Optionally, they're saved on shutdown and loaded on start, so viewers stay in their rooms through a restart or update.
- **Privacy by design:** member IDs are different for every server and room, and the logs contain no names, IDs or IP addresses.
- **Small and portable:** a single static Rust binary in a non-root Alpine image (amd64, arm64, arm/v7) with a built-in healthcheck, and a Helm chart with an optional Ingress.

The server is **not end-to-end encrypted**: it sees names, titles and play/pause in its rooms (never video, stream links or add-on addresses). If you need end-to-end encryption, use the plugin's Nostr rooms; the plugin's README [compares the two](https://github.com/t6fb3m59/stremiosync-plugin#nostr-rooms-or-a-server).

## Quick start

**Docker Compose:**

```sh
git clone https://github.com/t6fb3m59/stremiosync-server && cd stremiosync-server
# optional: set STREMIOSYNC_PASSWORD in docker-compose.yml
docker compose up -d --build
curl http://localhost:47801/health
```

The published image is `docker.io/logicalkarma/stremiosync`.

**Kubernetes (Helm):**

```sh
helm install sync oci://ghcr.io/t6fb3m59/charts/stremiosync -n media --create-namespace --set password.value=change-me
```

Add `--version 1.0.0` to pin a release; `deploy/helm/stremiosync` installs the chart from a clone instead.

The chart exposes the HTTP port through a Service (`ClusterIP` by default, or `NodePort`/`LoadBalancer`) and can add an Ingress.

## TLS in front

```
 Stremio Enhanced + plugin ══ wss:// ══ your TLS (reverse proxy, tunnel, …) ── http://server:47801
```

Stremio Enhanced runs the Stremio web app from `https://web.stremio.com`, so the browser only lets the plugin connect over **`wss://` with a certificate it trusts**; plain `ws://` is blocked except to `127.0.0.1`. Terminate TLS for the address your viewers will use and forward HTTP, including WebSocket upgrades, to port 47801. The [setup guide](docs/server-setup.md) has examples for Caddy (with a domain or a bare IP), nginx, Tailscale and Kubernetes.

The server runs as a single instance (rooms are in memory). A restart ends open rooms, unless `STREMIOSYNC_STATE_FILE` is set: then they're saved on shutdown and loaded on start, and viewers are back in their rooms a moment after the server is. See [keeping rooms through restarts](docs/server-setup.md#keeping-rooms-through-restarts), including why snapshots get slower on servers far above the default limits.

## Configuration

| Environment variable | Flag | Default | Description |
|---|---|---|---|
| `STREMIOSYNC_LISTEN` | `--listen` | `:47801` | Address to listen on (plain HTTP) |
| `STREMIOSYNC_PASSWORD` | `--password` | empty | Server password; recommended whenever the server is reachable from the internet |
| `STREMIOSYNC_ORIGINS` | `--origins` | Stremio's origins | Extra allowed browser origins, comma-separated |
| `STREMIOSYNC_MAX_ROOMS` | `--max-rooms` | `10000` | Most rooms open at once; when full, the room empty the longest makes way. `0` = no limit |
| `STREMIOSYNC_MAX_MEMBERS` | `--max-members` | `24` | Most people in a room. `0` = no limit |
| `STREMIOSYNC_STATE_FILE` | `--state-file` | empty (off) | Save the rooms to this file on shutdown (only when someone is connected) and load them on start, so viewers stay in their rooms through a restart. The file is deleted once loaded, and ignored if older than 5 minutes. About 30 bytes per viewer; at the default limits (240,000 viewers) about 7 MB, saved and loaded in well under a second. The image has a `/data` folder for it: mount a volume there and use `/data/rooms.snap` |
| `STREMIOSYNC_MAX_MESSAGES` | `--max-messages` | `20` | Messages a second per connection, with bursts of three seconds' worth; a faster connection is closed. The plugin sends about one a second. `0` = no limit |

By default, a server allows at most 10,000 rooms, 24 people per room, and 20 messages a second per connection (bursts of 60); the settings above change these. Fixed limits: 64 KiB per message and 256 connections waiting to join. After 20 wrong passwords (one more allowed every 3 s), password checks pause for everyone for a moment, which makes guessing a password online impractical.

## Connecting the plugin

In Stremio Enhanced: Settings → Plugins → StremioSync → **Servers**. Add your server's address (for example `watch.example.org`) and pick it for new rooms. A password is asked for once; the plugin keeps and sends only a key derived from it, never the password itself.

The server speaks room protocol version **1**, documented in the plugin's [protocol reference](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/protocol.md). A plugin speaking another version is refused with a clear message asking to update.

## Security

The server only accepts browser connections from Stremio's origins and never reads client IP addresses. [SECURITY.md](SECURITY.md) describes what it sees and keeps, and how to report a vulnerability.

## Development

Requires Rust (stable); the image builds with Docker.

```sh
cargo run -- --listen 127.0.0.1:47801     # run locally
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
docker build -t stremiosync .
```

## Documentation

- [Server setup](docs/server-setup.md): deployment and TLS examples
- [Protocol](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/protocol.md) and [how it works](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/how-it-works.md), in the plugin's repository

## Contributing

Issues and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md) first.

## License

Copyright © 2026 LogicalKarma and StremioSync contributors.

The StremioSync server is free software: you can redistribute it and/or modify it under the terms of the [GNU Affero General Public License](LICENSE), version 3 or (at your option) any later version. If you run a modified version of the server for others, the license requires you to offer them its source.
