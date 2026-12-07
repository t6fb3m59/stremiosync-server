# Security

## Reporting

Report security issues as normal [GitHub issues](../../issues) on this repository (the bug report form, with "Security:" at the start of the title). Please include what you found, how to reproduce it, and the server version (`curl https://your-server/health`). Don't include anyone's room codes, invites or server passwords. Issues with the plugin go to the [plugin repository](https://github.com/t6fb3m59/stremiosync-plugin/issues).

## Privacy model of the server

The server is trusted by whoever uses it. It isn't end-to-end encrypted: it sees display names, profile picture numbers, what is being watched and when, playback positions, source fingerprints and IP addresses. By default it stores nothing on disk; rooms live in memory and close 10 minutes after they're empty. With `STREMIOSYNC_STATE_FILE` set, it saves the rooms on shutdown, when anyone is connected: room tags, keys and settings, members' display names, picture numbers and public ids, what is playing, positions and source fingerprints (never room codes, passwords, secret ids or stream links). The file is readable only by the server's user and deleted as soon as the next start has loaded it. Use Nostr rooms for privacy from the operator.

What the server is built not to learn or keep:

- **No identity across rooms or servers.** The ID a member's plugin sends is different for every server and room (derived from the server's address and the room's code with a secret that never leaves the plugin; random when creating a room), so the server can't link one person's rooms by it. A reconnect to the same room still takes back the same place.
- **No system clock fingerprint.** The plugin sends clock checks shifted by a random amount that changes with every connection, and leaves out timestamps until its clock is in step with the server's, so the server can't tell how far a member's system clock is off.
- **The password never goes over the network.** It's checked with SCRAM-SHA-256 (RFC 5802, RFC 7677): on every start the server picks a random salt and derives its keys (600,000 PBKDF2-HMAC-SHA256 rounds); a login sends a proof that works only on that one connection, and the server proves it knows the password too, so a man in the middle learns nothing reusable and can't pose as the server. All the cryptography is from established libraries (RustCrypto's `pbkdf2`, `hmac`, `sha2` and `subtle` on the server, the browser's WebCrypto in the plugin).
- **Room codes never reach it.** The plugin that creates a room makes its code and gives the server only a tag (to find the room) and keys made from it; whoever joins proves the code without sending it (the same SCRAM-SHA-256 recipe as the password). So the code isn't on the wire, in the server's memory, its logs or a snapshot, and a recorded join can't be replayed.
- **No personal data in its logs.** It logs rooms opening and closing (by the start of their tag), member counts and errors: never names, titles, IDs, codes or IP addresses.
- **Addresses only to limit guessing.** Clients' addresses (or, with `STREMIOSYNC_TRUST_PROXY`, the one your proxy reports) are used only to limit wrong passwords and room codes per address: hashed with a key made fresh on every start, kept in memory, and forgotten a few minutes after the last wrong guess. Never logged or saved.
- **Never stream links or add-on addresses.** Only which title and episode is playing (`type/id/videoId`), its name, and fingerprints of the host's file (see below). With debrid, a stream link or a configured add-on's address contains the account's API key; those stay in each member's Stremio, and everyone plays with their own add-ons.

What can still link someone's sessions on one server: the name and picture they use (by default their Stremio profile's), their IP address (unless they use a VPN or Tor, and then the exit address), and what they watch and when. A reverse proxy in front of the server keeps its own logs; the [nginx example](docs/server-setup.md) turns access logs off.

## Threat model, in short

- Encrypted in transit up to the operator's TLS front, not end to end, by design: the server is meant to stay small and simple. It runs the room and sees names and titles in the clear, so its operator must be trusted.
- **Room codes are secrets.** Anyone with a room's code or invite can join it, so share them only with the people you want in. Codes have 16 characters (~79 bits, as in Nostr rooms) and wrong ones are limited, so they can't be guessed; they never travel, so they can't be sniffed either. A server password also keeps strangers from opening rooms on your server: set one whenever it's reachable from the internet.
- The server speaks plain HTTP; encryption comes from your TLS front (the plugin refuses unencrypted connections to anything but localhost). Traffic contains no media and no stream links.
- The server only accepts browser connections from Stremio's origins, and limits rooms (10,000 by default), members per room (24 by default), message sizes (64 KiB), how fast a connection may send (20 messages a second, bursts of 60, by default), and connections waiting to join (256).
- Wrong passwords (10 per address, then one every 3 s) and wrong room codes (20 per address, then one a second) are limited per address, and for the whole server too (100 and 200, for attacks from many addresses). One address guessing only holds itself up; a guessing attack from many addresses can make other people joining wait a moment, but members reconnecting to their own room never wait. Behind a reverse proxy, set `STREMIOSYNC_TRUST_PROXY` so the limits see viewers' addresses rather than the proxy's, and only if the server's own port can't be reached directly (a client could otherwise write its own `X-Forwarded-For`).
- The password is a shared secret for the server: it's kept as is in the server's settings and in each viewer's plugin storage, where anything that can read Stremio Enhanced's storage, other plugins included, could find it.
- Source fingerprints are HMAC-SHA256 keyed with the room code over the torrent hash, OpenSubtitles hash, or filename and size (64 bits). Someone with the room code can check a guess of which torrent the host plays; the server, which never has the code, can't.
- A member's `id` is a secret: other members only ever see a hash of it, so they can't take over someone's slot or crown.
