# Server setup

The StremioSync server is StremioSync's lightweight, low-complexity option for hosting rooms yourself: a single small container, no storage needed, no configuration beyond an optional password. It runs the rooms itself and is **not end-to-end encrypted**: TLS protects traffic up to your front end, but the server sees names, titles and play/pause in its rooms (never stream links: those, and the debrid keys in them, stay in each member's Stremio). [SECURITY.md](../SECURITY.md) lists what it sees and keeps. Run it only where you trust whoever operates it. If you need end-to-end encryption, use Nostr rooms instead (public relays or your own); see the [plugin's README](https://github.com/t6fb3m59/stremiosync-plugin#nostr-rooms-or-a-server).

The server serves **plain HTTP + WebSocket** (`/ws` for the plugin, `/health` for checks) and nothing else. It listens on 47801 inside its container; every setup below publishes it as **port 30801**, so your reverse proxy points at 30801 whichever you use. TLS, reverse proxying, port forwarding and DNS are up to you; see [TLS in front](#tls-in-front).

## Running it

**Docker Compose:**

```sh
docker compose up -d --build
```

That publishes port 30801 on this machine only (`127.0.0.1`), for a reverse proxy on the same machine; drop `127.0.0.1:` in `docker-compose.yml` if your proxy runs elsewhere. For a password, see [Password](#password).

**Plain Docker:**

```sh
docker build -t stremiosync .
docker run -d --name stremiosync --restart unless-stopped \
  -p 127.0.0.1:30801:47801 stremiosync
```

As with Compose, `127.0.0.1:` keeps the plain HTTP port to this machine; drop it if your proxy runs elsewhere.

**Kubernetes (Helm):**

```sh
helm install sync oci://ghcr.io/t6fb3m59/charts/stremiosync -n stremiosync --create-namespace \
  --set service.type=NodePort --set service.nodePort=30801
```

That publishes the server on port 30801 of every node: point your reverse proxy at `http://<node-ip>:30801` (the node's address, even when the proxy runs on that node). Without the two `service` settings the Service stays `ClusterIP`, reachable only inside the cluster, for an Ingress (below). It runs one replica (rooms are in memory; `Recreate` strategy), as UID 65532, with a read-only root filesystem and all capabilities dropped. Probes use `GET /health`.

**Kubernetes (Helm) with automatic updates** (needs [Keel](https://keel.sh)):

```sh
helm install sync oci://ghcr.io/t6fb3m59/charts/stremiosync -n stremiosync --create-namespace \
  --set service.type=NodePort --set service.nodePort=30801 --set autoUpdate.keel=true
```

It follows every new release and keeps viewers in their rooms through each update; see [automatic updates](#automatic-updates) to choose which releases.

To remove either:

```sh
helm uninstall sync -n stremiosync        # the server, its Service and the room snapshot volume
kubectl delete namespace stremiosync      # anything else you created there, such as a password Secret
```

If your StorageClass keeps volumes (`Retain`), the snapshot's disk stays behind as a `Released` volume in `kubectl get pv`; delete it with `kubectl delete pv <name>`.

It runs as a single instance: rooms are in memory, so a restart ends them unless [snapshots](#keeping-rooms-through-restarts) are on.

## Automatic updates

With [Keel](https://keel.sh) in the cluster, `--set autoUpdate.keel=true` lets Keel update the server on its own: it checks for a new image every 5 minutes (`autoUpdate.schedule`) and moves to the newest release.

- **Every release, by default:** a release can change the room protocol (its notes say so under **Upgrading**), and a server on a newer protocol refuses plugins on the old one: until your viewers update the plugin, they're put out of their rooms with "update the plugin", and the rooms aren't kept through that update. `autoUpdate.policy=minor` (stays on 1.x) or `patch` (stays on 1.1.x) limits which releases Keel takes, but a protocol change isn't tied to a major version: check the release notes before letting an update through.
- **Rooms survive the update:** with auto-updates on, the chart also turns on `roomSnapshot`, a small volume (`roomSnapshot.size`, 128 Mi) where the rooms are [saved on shutdown and loaded on start](#keeping-rooms-through-restarts), so viewers are back in their room a moment after each update. It needs a default StorageClass (or `roomSnapshot.storageClass`). `roomSnapshot.enabled=false` turns it off; `true` turns it on without auto-updates.
- **The chart itself:** Keel updates the image only. A new chart version is still a `helm upgrade`; set `image.tag` to the version you upgrade to, or leave it empty to follow the chart.

## Password

Optional. Without one, anyone who knows your server's address can open rooms on it, though nobody gets into a room without its code. With one, only the people you give it to can use the server.

Set it as `STREMIOSYNC_PASSWORD`:

- **Docker Compose:** in `docker-compose.yml`, `STREMIOSYNC_PASSWORD: "your password"`.
- **Plain Docker:** add `-e STREMIOSYNC_PASSWORD='your password'` to `docker run`.
- **Kubernetes (Helm):** `--set password.value='your password'` (the chart keeps it in a Secret), or your own Secret with `--set password.existingSecret=<name>`.

Viewers enter it in Stremio Enhanced under Settings → Plugins → StremioSync → **Servers**, next to your server, and the plugin checks it with the server straight away. The password never goes over the network: the plugin and the server prove to each other that they know it (SCRAM-SHA-256, the standard login scheme PostgreSQL uses too; details in the [protocol](https://github.com/t6fb3m59/stremiosync-plugin/blob/main/docs/protocol.md#server-passwords)). To change it, set the new one and restart the server; viewers enter the new one once. Pick a long random one: someone who records a login could try to guess a short one offline. A password with control characters or other characters SASLprep doesn't allow stops the server at start, with a message saying which.

## Configuration

Set with environment variables or the matching flags (`stremiosync-server --help`). In the Helm chart: `password`, `origins`, `trustedProxies`, `invite.*`, `limits.*`, `logging.*` and `roomSnapshot.*` (see its `values.yaml`).

| Environment variable | Flag | Default | Description |
|---|---|---|---|
| `STREMIOSYNC_LISTEN` | `--listen` | `:47801` | Address to listen on (plain HTTP) |
| `STREMIOSYNC_PASSWORD` | `--password` | empty (open) | Server password; see [Password](#password). Recommended whenever the server is reachable from the internet |
| `STREMIOSYNC_ORIGINS` | `--origins` | Stremio's origins | Extra allowed browser origins, comma-separated |
| `STREMIOSYNC_TRUSTED_PROXIES` | `--trusted-proxies` | this machine | Reverse proxies whose `X-Forwarded-For` is believed, so the per-address limits are per viewer, not per proxy: addresses and ranges, comma-separated, or `none`. The default covers a proxy on the same machine, in Docker, or a Kubernetes ingress. Without a reverse proxy (viewers reach the server through Docker's port mapping or a NodePort), set `none`: those pass on whatever header a viewer writes |
| `STREMIOSYNC_INVITE_TEXT` | `--invite-text` | the plugin's | What invites to this server's rooms start with, instead of "Join my Stremio watch party:". Empty = just the link. At most 100 characters |
| `STREMIOSYNC_INVITE_LINES` | `--invite-lines` | the plugin's | Lines invites end with, one per line; each room picks one at random. Blank lines are skipped; empty = no line. At most 1,000 lines of 100 characters |
| `STREMIOSYNC_MAX_ROOMS` | `--max-rooms` | `10000` | Most rooms open at once; when full, the room empty the longest makes way. `0` = no limit |
| `STREMIOSYNC_MAX_MEMBERS` | `--max-members` | `24` | Most people in a room. `0` = no limit |
| `STREMIOSYNC_MAX_MESSAGES` | `--max-messages` | `20` | Messages a second per connection, with bursts of three seconds' worth; a faster connection is closed. The plugin sends about one a second. `0` = no limit |
| `STREMIOSYNC_SERVER_GUESS_LIMIT` | `--server-guess-limit` | `0` | Wrong passwords, and wrong room codes, a minute for the whole server, on top of the per-address limits; when used up, people joining wait, members reconnecting don't. `0` = no limit |
| `STREMIOSYNC_ADDRESS_MEMBERS` | `--address-members` | `8` | Most people in one room from one address. Always applies: a room's host can't turn it off. `0` = each room's host decides (rooms that limit it themselves allow 8) |
| `STREMIOSYNC_ADDRESS_CONNECTIONS` | `--address-connections` | `64` | Most open connections from one network (an IPv6 /56). `0` = no limit |
| `STREMIOSYNC_ADDRESS_ROOMS` | `--address-rooms` | `10` | Most rooms one network (an IPv6 /56) may have open, opened at once, then one a minute. `0` = no limit |
| `STREMIOSYNC_STATE_FILE` | `--state-file` | empty (off) | Save the rooms here on shutdown and load them on start; see [below](#keeping-rooms-through-restarts). The image has a `/data` folder for it: mount a volume there and use `/data/rooms.snap` |
| `STREMIOSYNC_LOG_LEVEL` | `--log-level` | `info` | How much to log: `error`, `warn`, `info` (start, shutdown, saved rooms, summaries, problems) or `debug` (also each room opening and closing, and people joining, leaving and dropping out) |
| `STREMIOSYNC_LOG_SUMMARY` | `--log-summary` | `300` | Seconds between summary lines (rooms, people connected, people watching), logged only when the totals changed, so an idle server stays quiet. `0` = none |

By default, a server allows at most 10,000 rooms, 24 people per room, and 20 messages a second per connection (bursts of 60). Fixed limits: 64 KiB per message, and 2,048 connections waiting to join, 8 of them from one network (unless connections per network are unlimited). Wrong passwords are limited to 10 per address (then one every 3 s) and wrong room codes to 20 per address (then one a second); members reconnecting to their own room are never held up. That makes guessing a password or a room code online impractical.

Against floods, one address may have at most 8 people in a room, and one network 64 open connections and 10 rooms open, opened at once, then one a minute. For people in a room an IPv6 address counts by its /64, the block a home gets; for connections and rooms by its /56, since many homes get 256 of those blocks. Someone with many networks can still fill an open server's rooms: a server password stops that. These limits only count viewers the server can tell apart: connections from a local-network address that isn't a trusted proxy (`STREMIOSYNC_TRUSTED_PROXIES`), or that doesn't send `X-Forwarded-For`, aren't counted, so a proxy you forgot to trust or set up doesn't lock everyone out together (the log says so once). The server sends its room limits to the plugin, and a room's own settings (its size, and its limit per address when the server has none) can only be stricter.

## Keeping rooms through restarts

The server keeps everything in memory, which is what keeps it fast, and nothing is stored. A restart or update would end every room, so the server can hand its rooms to the next start instead: with `STREMIOSYNC_STATE_FILE` set (or the chart's `roomSnapshot`), it saves them on shutdown, tells the viewers it's restarting, and the next start loads them. Viewers keep playing meanwhile and are back in the same room, with the same host, a moment after the server is up.

The snapshot only bridges one restart. It's written only when someone is connected, read once on start, and deleted as soon as it's loaded. It's small: about 30 bytes per viewer, so about 7 MB at the default limits. One that can't be used (older than 5 minutes, damaged, or from another release) is dropped with a line in the log, and its viewers see their room closed, as after a restart without snapshots. A restored room nobody returns to within a minute closes quietly.

> [!WARNING]
> Saving and loading take time in proportion to the viewers on the server, and viewers wait through both. Measured with every name and title at its longest: about 0.5 s at the default limits (10,000 rooms × 24 people = 240,000 viewers), 2 s at a million, and about 7 s at three million. If you raise the limits for a larger public server, snapshots slow restarts down more and more, and past about 2 million viewers the save may not finish before Docker (10 s) or Kubernetes (30 s by default) stops the container. Leave snapshots off for a server that large.

## TLS in front

```text
 Stremio Enhanced + plugin ══ wss:// ══ your TLS (reverse proxy, tunnel, …) ── http://server:30801
```

Stremio Enhanced runs on `https://web.stremio.com`, so Chromium only lets the plugin connect with **`wss://` and a certificate it trusts**. Plain `ws://` works only for `127.0.0.1`, and self-signed certificates are rejected without a prompt. Terminate TLS for the address your viewers will use and forward everything, including WebSocket upgrades, to port 30801: `127.0.0.1:30801` with Docker on the same machine, `<node-ip>:30801` with Kubernetes. Viewers enter that HTTPS address.

**Caddy (domain):**

```caddyfile
watch.example.org {
	reverse_proxy 127.0.0.1:30801
}
```

**Caddy (bare public IP):** Let's Encrypt issues 6-day certificates for public IPs (since January 2026, `shortlived` profile only); Caddy renews them. LAN IPs can't get one.

```caddyfile
203.0.113.7 {
	tls {
		issuer acme {
			profile shortlived
		}
	}
	reverse_proxy 127.0.0.1:30801
}
```

**nginx:** HTTPS only, modern TLS, per-address limits, and nothing passed on that the server doesn't need.

```nginx
# in the http {} block: per-address limits
limit_conn_zone $binary_remote_addr zone=ss_conn:10m;
limit_req_zone  $binary_remote_addr zone=ss_req:10m rate=10r/s;

server {
    listen 80;
    listen [::]:80;
    server_name watch.example.org;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl;
    listen [::]:443 ssl;
    http2 on;
    server_name watch.example.org;

    ssl_certificate     /etc/letsencrypt/live/watch.example.org/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/watch.example.org/privkey.pem;
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_prefer_server_ciphers off;
    ssl_session_tickets off;
    add_header Strict-Transport-Security "max-age=63072000" always;
    add_header X-Content-Type-Options nosniff always;
    server_tokens off;
    access_log off;

    client_max_body_size 64k;   # nothing StremioSync accepts has an HTTP body
    limit_conn ss_conn 20;      # open connections per address (a viewer holds one)
    limit_req  zone=ss_req burst=20 nodelay;  # connects and health checks; WebSocket messages aren't requests

    location / {
        proxy_pass http://127.0.0.1:30801;   # Kubernetes: http://<node-ip>:30801
        proxy_http_version 1.1;
        proxy_set_header Host $host;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;   # each viewer's address, for the guess limits
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_buffering off;
        proxy_read_timeout 1h;  # rooms are long-lived WebSockets
        proxy_send_timeout 1h;
    }
}
```

**Tailscale (no open ports):** `tailscale serve --bg 30801` on the server, then viewers on your tailnet use `yourbox.your-tailnet.ts.net`.

**Kubernetes:** point your existing Ingress / Gateway / LoadBalancer TLS at the Service port 47801 (WebSocket support on, with long idle timeouts), or turn on the chart's Ingress. With ingress-nginx it comes with the settings above (hour-long timeouts, HTTPS redirect, per-address limits, a 64 KB body cap; `ingress.nginxDefaults=false` for other controllers):

```sh
helm install sync oci://ghcr.io/t6fb3m59/charts/stremiosync -n stremiosync --create-namespace \
  --set ingress.enabled=true \
  --set 'ingress.hosts[0].host=watch.example.org' \
  --set 'ingress.tls[0].secretName=stremiosync-tls' --set 'ingress.tls[0].hosts[0]=watch.example.org'
```

Viewers then enter the HTTPS address (`watch.example.org`, `203.0.113.7`, or `host:port` when it isn't 443).
