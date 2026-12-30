# Architecture

Part of [ZOOMRIYA Connect](../README.md), the Direct+ design.

How the code is put together, what each part knows, and what it trusts. For
a gentler tour, read [How it works](how-it-works.md) first.

## The parts

| Part | Runs on | Job |
|---|---|---|
| `connectd/` | The box | Pairing, the device list, the link (iroh), the box's relay and onion service, introductions, the family's own name, the guests' port, Box Desktop's API |
| `crates/keys` | Everywhere | Box and device keys; SPAKE2 for laptop pairing; the secret and the sealed messages for introductions |
| `crates/proto` | Everywhere | What the apps and connectd say to each other |
| `crates/link` | The apps | Finding the box (home network, introductions), pairing, the connection and its path |
| `crates/tor` | The box and the apps | Tor through Arti: the box's onion services, the apps' proxy to the box's relay, bridges |
| `laptop/` | Laptops | The laptop app's core and command line: the browser server on `*.localhost:7480` |
| `laptop/app` | Laptops | The tray app (Tauri) |
| `crates/punch` | The box and the apps | The public IPv4 address and port, as public STUN servers see it (`servers.rs`), given to iroh for punching: asked from another port first, and on Linux from iroh's own if the router changes port numbers. For routers that use a new port for every destination and count up, the ports they just used (`counter.rs`). Opening packets with a low TTL, so that the other side's router does not refuse them (`opening.rs`, Linux only) |
| `crates/meet` | The box and the apps | Small sealed messages through public Nostr servers, for devices and guests' browsers that want to connect |
| `crates/ffi` | — | The phone app's bindings (later) |

## connectd, module by module

| Module | Job |
|---|---|
| `daemon.rs` | Starts everything; holds the shared state (`Ctx`) |
| `devices.rs` | The device list (`devices.json`): pairing codes, laptops' SPAKE2 steps, removing |
| `link.rs` | The iroh endpoint on the box's port: pairing (`zoomriya/pair/1`), the link (`zoomriya/link/1`), control and web streams to the box's own web servers |
| `relay.rs` | iroh's relay on 127.0.0.1, letting in the box and paired devices only |
| `reach.rs`, `net.rs` | The outside address and the box's lasting IPv6 addresses: what devices are told |
| `away.rs` | Remote access away from home, on or off |
| `names.rs`, `dns_update.rs` | The family's own name: RFC 2136 updates with a TSIG key, Let's Encrypt through the DNS check, the certificate logs |
| `guests.rs` | The guests' port (TCP 8443), checked from outside through Tor; `guests.json` for Photos |
| `meet.rs` | The box on the public Nostr servers: answers paired devices that want to connect, and sends towards them so the router lets them in (`crates/keys/src/meet.rs` seals the messages) |
| `web_guests.rs` | Guests' browsers: sealed offers and answers over the same servers, while a guest link is on (`crates/keys/src/guest.rs` seals them) |
| `webrtc.rs`, `webrtc/` | Their connections: one UDP socket and str0m (`webrtc.rs`, `sockets.rs`), each guest (`session.rs`), addresses in offers and answers (`sdp.rs`), and requests passed on to the gateway's guests-only site (`forward.rs`) |
| `api.rs` | Box Desktop's API on a Unix socket (group `zoomriya-connect-api`) |

### Its API

| Route | What |
|---|---|
| `GET /v1/status` | Devices, connections, pairing, how the box is reached, Tor, remote access, the port |
| `GET /v1/devices`, `DELETE /v1/devices/{id}`, `POST /v1/devices/{id}/name` | The device list |
| `POST /v1/pairing`, `DELETE /v1/pairing` | Pairing codes |
| `PUT /v1/away` | Remote access on or off; Tor runs only while it is on |
| `GET`, `PUT`, `DELETE /v1/names` | The family's own name (the key is never shown) |
| `GET /v1/guests` | The guests' port, and whether the box listens for guests' browsers |

Box Desktop passes on only these routes, for a signed-in admin; removing a
device and changing the own name ask for the password again
(zoomriya-os `packages/box-desktop/src/connect.go`).

### Its files

| File (`/data/zoomriya-connect/`) | What | Who reads it |
|---|---|---|
| `box.key` | The box key | connectd |
| `devices.json` | Paired devices and their keys | connectd |
| `meet-box.key` | The box's own secret for introductions; each device gets one made from it for that device alone | connectd |
| `meet.key` | The one secret earlier versions gave every device; deleted once each has its own | connectd, and devices from before |
| `away.json`, `names.json` | Remote access; the own name and its DNS key | connectd |
| `tor/`, `tor-cache/` | Tor's state (the onion service's key) and cache | connectd |
| `acme.json`, `certificates.json` | The Let's Encrypt account; the certificates it asked for | connectd |
| `certificate/connect.pem` | The own name's certificate and key | The OS agent, which serves it |
| `guest.key` | The guest key (X25519); its public half is in guest links | connectd |
| `/run/zoomriya-link/guests.json` | The guests' port's address, once it works; the start of links to the viewer page | The apps' gateway (group `zoomriya-link`) |

## On the wire

| What | How |
|---|---|
| Device ↔ box | iroh (QUIC, TLS 1.3), keyed to the box key and the device's link key; ALPN `zoomriya/link/1` |
| Streams | One control stream (hello, the box's addresses), one stream per web request, named by target (`apps`, `desktop`) |
| Guest's browser ↔ box | WebRTC data channel `zoomriya-guest`: a request is JSON (`id`, `method`, `path`, `body`); the answer is JSON (`id`, `status`, `type`, `length`), then binary parts |
| To the box's web servers | Plain HTTP on Unix sockets in `/run/zoomriya-link/` (group `zoomriya-link`) |
| Through Tor | iroh's relay protocol over HTTP to `<onion>:80`, through the app's CONNECT proxy, which reaches only that address |
| On the home network | mDNS `_zoomriya-link._udp.local.`, TXT `key=<box key>` |

## What each part knows

| Part | Knows | Does not know |
|---|---|---|
| The box | Its devices and their keys | Anything about other homes |
| A paired device | The box's key, addresses, meet secret, onion address | Other devices' keys |
| The STUN servers | A question with nothing in it but a new random ID, from the public address | That it is a ZOOMRIYA Box, which family, any data |
| The Nostr servers | Sealed messages under topics that change daily, and the addresses they come from: the box's while remote access is on, a device's while it connects | Which family, which device, what is said |
| Tor relays | That someone reaches an onion service | Who, and what is said (iroh's encryption inside Tor's) |
| ZOOMRIYA | Nothing | Everything: there is no ZOOMRIYA server |
