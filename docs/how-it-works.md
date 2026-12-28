# How it works

Part of [ZOOMRIYA Connect](../README.md), the Direct+ design.

This page follows a phone or laptop from pairing to seeing the family's
photos, away from home. There is no ZOOMRIYA server anywhere in it.

| Word | Meaning |
|---|---|
| The box | The family's ZOOMRIYA Box, at home |
| connectd | The program on the box that lets paired devices in |
| The app | ZOOMRIYA Connect: built into the ZOOMRIYA app on a phone, or its own small app on a laptop |
| iroh | The connection library: encrypted QUIC between two keys, over any path |

## 1. Pairing, once, at home

| Step | Phone | Laptop |
|---|---|---|
| 1 | An admin opens Box Desktop › Control Panel › Devices › **Pair a phone** | An admin chooses **Add a laptop** |
| 2 | The box shows a QR code, for ten minutes | The box shows a short code, such as `K7P4-QXWM`, for ten minutes |
| 3 | The phone scans it on the home network | The laptop app finds the box on the home network and asks for the code |
| 4 | The phone proves it holds the code's secret | The laptop proves it knows the code without sending it (SPAKE2); three tries |
| 5 | The box adds the device to **its own list**, with the device's keys | The same |
| 6 | The box gives the app what it needs from away: its addresses, the secret behind its record in the DHT, its onion address | The same |

No internet is needed, no account is made, and nothing is sent to ZOOMRIYA.

## 2. Opening the app away from home

The app tries every way at once; the first to answer carries the data.

| Way | What it is | When it works |
|---|---|---|
| Remembered addresses | Where the box was last time | Most days, when nothing changed |
| The box's record in the DHT | The box publishes its addresses, sealed and signed, in the BitTorrent DHT; only paired devices can find and read it | When the home's address changed |
| Direct over IPv6 | The box's own lasting IPv6 address | Homes and networks with IPv6 |
| A port the router opened | The box asks the router itself (UPnP, NAT-PMP, PCP) | Homes with their own IPv4 address |
| The box's own relay, through Tor | The box runs an iroh relay behind a Tor onion service | Always, from anywhere: the last resort |

Through the relay, iroh keeps punching for a direct path and moves the
connection to it without dropping anything. On this machine's tests, Tor
took 10 to 14 seconds and the move to direct under 2 seconds.

## 3. Who gets in

| Check | Where |
|---|---|
| The device's link key is on the box's list | Every connection, every stream, every path |
| The relay lets in only the box and paired devices | The relay, on each connection |
| Removing a device in Box Desktop | Cuts its connections at once |
| Remote access turned off in Box Desktop | Only the home network; the record and the relay stop at once |

There are no passes, tokens or clocks to trust: the box's list decides.

## 4. Using the apps

| Device | How the apps open |
|---|---|
| Phone | Inside the ZOOMRIYA app |
| Laptop | In the laptop's own browser: the apps at `http://zoomriya.localhost:7480`, Box Desktop at `http://zoomriyabox.localhost:7480`. The laptop app carries each request to the box, encrypted |

Away from home, the app tries three ways at once, and the first to connect
wins:

| Way | Needs |
|---|---|
| The box's addresses, remembered or from its sealed record in the DHT | A way in that is already open: an opened port, or IPv6 |
| An introduction: both sides tell each other their addresses in sealed messages on public Nostr servers, and send to each other at once | A network that lets web traffic and UDP through |
| The box's relay through Tor | A network that lets Tor through |

When the box is not reached, the app's menu says which side the trouble is on,
and its log (`connect.log` in the app's folder, on the laptop only) says more.

When the connection runs through the relay, the apps send less: Photos shows
thumbnails first, videos and big uploads wait for a direct path, and Chat
shows messages at once and sends them in the background. Nothing on screen
says why.

### Laptop addresses

| To open | Through the laptop app (home or away) | Straight to the box (home network only) |
|---|---|---|
| The apps | `http://zoomriya.localhost:7480` | `https://zoomriya-xxxx.local` |
| Box Desktop | `http://zoomriyabox.localhost:7480` | `https://zoomriya-xxxx.local:7443` |

| | |
|---|---|
| `.localhost` addresses | The same on every laptop, whatever the box is called; answered by the laptop app |
| `.local` addresses | Carry the box's own name, chosen from its hardware and never changed; the box's home address (`https://192.168.x.x:7443`) works too |
| Mixed names | Do not exist: `zoomriya.xxxx.localhost` or `https://zoomriya.localhost` open nothing |

### Why plain HTTP through the app

| Part of the trip | Where it runs | Encryption |
|---|---|---|
| Browser → laptop app | Inside the laptop only, on loopback (127.0.0.1); never on a network | None needed; only the two names above are answered, and only with the session cookie |
| Laptop app → box | The home network, or the internet away from home | End to end, with the keys pinned at pairing; Tor adds its own layer on top when used |

| Why not HTTPS on `localhost` too | |
|---|---|
| No certificate exists | Public authorities never sign `localhost`. Our own would need an authority in every browser allowed to vouch for `localhost`, a much wider power than the box's (`.local` names and home addresses only) |
| Browsers already treat it as secure | `http://*.localhost` is a secure context: sign-in, secure cookies and the rest work as on HTTPS |
| It would add nothing | It would encrypt traffic that never leaves the laptop, at a cost in speed |

The `.local` addresses do use HTTPS: there the browser talks to the box
straight over the home network, with no laptop app in between, so another
device on the same network could otherwise read it.

### The warning on the `.local` addresses

The laptop app does not change what the laptop trusts, so a browser warns once
at a `.local` address. The app's own addresses never do, and browsers treat
them as secure: the microphone and camera work there.

| Case | What happens |
|---|---|
| Opened from the app, `http://zoomriya.localhost:7480` | No certificate, no warning |
| `https://<name>.local`, typed in a browser | A warning; the person may continue |
| A laptop whose app, before 0.1.5, made it trust the box | Still no warning, until it is unpaired or the app is uninstalled. A browser that has opened the address then refuses it, without a way to continue: use the app, or clear that site in the browser |

## 5. Guests

Guests have only a browser. Their link opens a viewer page, which connects
directly to the box and shows the shared albums, nothing else. No domain and
no open port is needed. With the family's own domain and an open port, links
go to `https://share.home.<domain>:8443` instead. See [Sharing and names](sharing-and-names.md).
