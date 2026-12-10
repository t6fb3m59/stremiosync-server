# StremioSync server

[![CI](https://github.com/t6fb3m59/stremiosync-server/actions/workflows/ci.yml/badge.svg)](https://github.com/t6fb3m59/stremiosync-server/actions/workflows/ci.yml)
[![License: AGPL v3+](https://img.shields.io/badge/license-AGPL--3.0--or--later-blue.svg)](LICENSE)

A small, self-hosted room server for [StremioSync](https://github.com/t6fb3m59/stremiosync-plugin), the watch-together plugin for Stremio Enhanced.

The plugin works without a server: by default its rooms run through public Nostr relays, end-to-end encrypted. This server is the alternative for people who want their own box with as few moving parts as possible. One container holds any number of rooms, stores nothing by default, and serves plain HTTP and WebSocket on a single port; TLS is provided by whatever you put in front of it.

> Not affiliated with Stremio or Stremio Enhanced.

## Features

- **Rooms by code:** 16-character room codes that are the room's secret (as in Nostr rooms), an optional server password, playback control for everyone or only the host, and a host who stays host through a brief disconnect.
- **One authoritative play state per room**, with NTP-style clock checks, and plays and speed changes scheduled so every player changes at the same moment.
- **Room rules** set by the host: pause when someone drops out, wait for everyone, only the host or nobody to load, remember the host, a maximum time difference, and how far behind or ahead a player may be.
- **Nothing stored by default:** rooms live in memory and close 10 minutes after they're empty. Optionally, they're saved on shutdown and loaded on start, so viewers stay in their rooms through a restart or update.
- **Privacy by design:** room codes and passwords never reach the server, member IDs are different for every server and room, and the logs contain no names, IDs, codes or IP addresses.
- **Small and portable:** a single static Rust binary in a non-root Alpine image (amd64, arm64, arm/v7) with a built-in healthcheck, and a Helm chart with an optional Ingress.

The server is **not end-to-end encrypted**: it sees names, titles and play/pause in its rooms (never video, stream links or add-on addresses). If you need end-to-end encryption, use the plugin's Nostr rooms; the plugin's README [compares the two](https://github.com/t6fb3m59/stremiosync-plugin#nostr-rooms-or-a-server).

## Quick start

**Docker Compose:**

```sh
git clone https://github.com/t6fb3m59/stremiosync-server && cd stremiosync-server
# optional: a password, see docs/server-setup.md#password
docker compose up -d --build
curl http://localhost:30801/health
```

The published image is `docker.io/logicalkarma/stremiosync`.

**Kubernetes (Helm):**

```sh
helm install sync oci://ghcr.io/t6fb3m59/charts/stremiosync -n stremiosync --create-namespace \
  --set service.type=NodePort --set service.nodePort=30801
```

Add `--version 1.2.0` to pin a release; `deploy/helm/stremiosync` installs the chart from a clone instead.

**Kubernetes (Helm) with automatic updates** (needs [Keel](https://keel.sh)):

```sh
helm install sync oci://ghcr.io/t6fb3m59/charts/stremiosync -n stremiosync --create-namespace \
  --set service.type=NodePort --set service.nodePort=30801 --set autoUpdate.keel=true
```

It follows every new release and keeps viewers in their rooms through each update; see [automatic updates](docs/server-setup.md#automatic-updates) to choose which releases.

Both publish the server on port 30801 of your nodes, for your reverse proxy. The chart can also use an Ingress instead; see the [setup guide](docs/server-setup.md). To require a password, see [Password](docs/server-setup.md#password).

## Next steps

- **Put TLS in front.** The plugin only connects over `wss://` with a certificate the browser trusts, so the server needs a reverse proxy or tunnel that terminates TLS and forwards to port 30801. The [setup guide](docs/server-setup.md#tls-in-front) has examples for Caddy, nginx, Tailscale and Kubernetes.
- **Adjust the settings** if you need to: the password, room and message limits, and keeping rooms through restarts are all in [Configuration](docs/server-setup.md#configuration).

## Connecting the plugin

In Stremio Enhanced: Settings → Plugins → StremioSync → **Servers**. Add your server's address (for example `watch.example.org`) and pick it for new rooms. If the server has a password, a field for it appears next to the server there; the plugin checks it with the server, and proves it on each connection without ever sending it.

The server speaks room protocol version **3**, documented in the plugin's [protocol reference](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/protocol.md). A plugin speaking another version is refused with a clear message asking to update.

## Security

The server only accepts browser connections from Stremio's origins, and uses client addresses only to limit guessing (hashed, in memory, for a few minutes). [SECURITY.md](SECURITY.md) describes what it sees and keeps, and how to report a vulnerability.

## Development

Requires Rust (stable); the image builds with Docker.

```sh
cargo run -- --listen 127.0.0.1:47801     # run locally
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
docker build -t stremiosync .
```

## Documentation

- [Server setup](docs/server-setup.md): running it, configuration, keeping rooms through restarts, and TLS examples
- [Protocol](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/protocol.md) and [how it works](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/how-it-works.md), in the plugin's repository

## Contributing

Issues and pull requests are welcome. Please read [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md) first.

## License

Copyright © 2026 LogicalKarma and StremioSync contributors.

The StremioSync server is free software: you can redistribute it and/or modify it under the terms of the [GNU Affero General Public License](LICENSE), version 3 or (at your option) any later version. If you run a modified version of the server for others, the license requires you to offer them its source.
