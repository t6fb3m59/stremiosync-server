# Security

## Reporting

Report security issues as normal [GitHub issues](../../issues) on this repository (the bug report form, with "Security:" at the start of the title). Please include what you found, how to reproduce it, and the server version (`curl https://your-server/health`). Don't include anyone's room codes, invites or server passwords. Issues with the plugin go to the [plugin repository](https://github.com/t6fb3m59/stremiosync-plugin/issues).

## Privacy model of the server

The server is trusted by whoever uses it. It isn't end-to-end encrypted: it sees display names, profile picture numbers, what is being watched and when, playback positions, source fingerprints and IP addresses. By default it stores nothing on disk; rooms live in memory and close 10 minutes after they're empty. With `STREMIOSYNC_STATE_FILE` set, it saves the rooms on shutdown, when anyone is connected: room codes and settings, members' display names, picture numbers and public ids, what is playing, positions and source fingerprints (never passwords, secret ids or stream links). The file is readable only by the server's user and deleted as soon as the next start has loaded it. Use Nostr rooms for privacy from the operator.

What the server is built not to learn or keep:

- **No identity across rooms or servers.** The ID a member's plugin sends is different for every server and room (derived from the server's address and the room's code with a secret that never leaves the plugin; random when creating a room), so the server can't link one person's rooms by it. A reconnect to the same room still takes back the same place.
- **No system clock fingerprint.** The plugin sends clock checks shifted by a random amount that changes with every connection, and leaves out timestamps until its clock is in step with the server's, so the server can't tell how far a member's system clock is off.
- **The password never goes over the network.** It's checked with SCRAM-SHA-256 (RFC 5802, RFC 7677): on every start the server picks a random salt and derives its keys (600,000 PBKDF2-HMAC-SHA256 rounds); a login sends a proof that works only on that one connection, and the server proves it knows the password too, so a man in the middle learns nothing reusable and can't pose as the server. All the cryptography is from established libraries (RustCrypto's `pbkdf2`, `hmac`, `sha2` and `subtle` on the server, the browser's WebCrypto in the plugin).
- **No personal data in its logs.** It logs rooms opening and closing, member counts and errors: never names, titles, IDs or IP addresses (it doesn't read the client's address, or a proxy's `X-Forwarded-For`).
- **Never stream links or add-on addresses.** Only which title and episode is playing (`type/id/videoId`), its name, and fingerprints of the host's file (see below). With debrid, a stream link or a configured add-on's address contains the account's API key; those stay in each member's Stremio, and everyone plays with their own add-ons.

What can still link someone's sessions on one server: the name and picture they use (by default their Stremio profile's), their IP address (unless they use a VPN or Tor, and then the exit address), and what they watch and when. A reverse proxy in front of the server keeps its own logs; the [nginx example](docs/server-setup.md) turns access logs off.

## Threat model, in short

- Encrypted in transit up to the operator's TLS front, not end to end, by design: the server is meant to stay small and simple. It runs the room and sees names and titles in the clear, so its operator must be trusted.
- The server is reachable from the internet. Set a server password; room codes alone are not a secret.
- The server speaks plain HTTP; encryption comes from your TLS front (the plugin refuses unencrypted connections to anything but localhost). Traffic contains no media and no stream links.
- The server only accepts browser connections from Stremio's origins, and limits rooms (10,000 by default), members per room (24 by default), message sizes (64 KiB), how fast a connection may send (20 messages a second, bursts of 60, by default), and connections waiting to join (256).
- Wrong passwords are limited for the whole server (20, then one every 3 s), since it never reads client addresses: during a guessing attack, legitimate users may have to wait a minute too. A per-address limit at your reverse proxy (as in the nginx example) keeps one address from causing that.
- The password is a shared secret for the server: it's kept as is in the server's settings and in each viewer's plugin storage, where anything that can read Stremio Enhanced's storage, other plugins included, could find it.
- Source fingerprints are HMAC-SHA256 keyed with the room code over the torrent hash, OpenSubtitles hash, or filename and size (64 bits). Someone with the room code can check a guess of which torrent the host plays, which includes a server's operator; nobody else can.
- A member's `id` is a secret: other members only ever see a hash of it, so they can't take over someone's slot or crown.
