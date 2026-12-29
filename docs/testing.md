# Testing

Part of [ZOOMRIYA Direct+](../README.md).

This page is for the people building Direct+.

## On every change

| Command | What |
|---|---|
| `cargo test --workspace` | Unit tests, and connectd's end-to-end tests (`connectd/src/e2e.rs`): pairing a phone and a laptop with no internet, the link, web streams, removed devices cut off |
| `cargo clippy --workspace --all-targets -- -D warnings` | No warnings |
| `./deny.sh` | Licences, bans, sources and advisories (`deny.toml`, with the reasons for each exception) |
| In zoomriya-os | `go test ./...`; `npx vitest run` and `npx svelte-check` for Box Desktop |

## By hand, on a real network

A test connectd runs beside the real one with its own settings: another
port, data folder and API socket, and targets pointing at a local web server.

```
zoomriya-connectd run --config test/connectd.toml
curl --unix-socket test/api.sock -H 'Content-Type: application/json' \
     -d '{"laptop":true,"name":"Test"}' http://box/v1/pairing
XDG_DATA_HOME=test/laptop zoomriya-laptop pair CODE
```

| Command | Checks | Result so far (one home: IPv4 shared, IPv6 open) |
|---|---|---|
| `zoomriya-laptop check-tor` | Connects only through the box's relay over Tor, then watches for the move to a direct path | ✅ 10 to 14 s through Tor, direct 0.5 to 1.5 s later |
| `zoomriya-laptop check-nostr` | Connects only by an introduction on the public Nostr servers, with STUN: no Tor, no remembered address | ✅ On one computer, over IPv6: 2.2 s, three times of three |
| `zoomriya-laptop check-address` | This network's public address, by STUN | ✅ 0.2 s at home, 0.3 to 0.4 s on mobile data |
| `check-tor` from a laptop that is not paired | The relay turns it away | ✅ |
| `PUT /v1/away {"on": false}`, then `check-tor` | Turned away | ✅ |
| `zoomriya-laptop run` | The browser at `zoomriya.localhost:7480` | ✅ |

## On a real box

20 December 2026: a ZOOMRIYA Box and a Linux laptop on the same network.

| Check | Result |
|---|---|
| connectd's unit: Tor's folders, `ProcSubset=pid`, 256 MB limit | ✅ No restarts, about 37 MB used |
| Found over mDNS, paired with the short code | ✅ 4 s |
| `check-tor`, twice | ✅ 13.3 s and 8.5 s through Tor, direct 1.3 s and 0.8 s later |
| Both addresses open up to the sign-in page, as a secure context | ✅ Chromium, Firefox, WebKit 26.6 on Linux (not Safari itself) |
| A launch link used twice, or no cookie | ✅ Refused |
| Signed in: the apps in Box Desktop's windows, live updates, WebSockets | Not yet |

The same day, the laptop on a phone's mobile data with a weak signal (IPv4 and
IPv6), and the box behind a router that had opened no port for it:

| Check | Result |
|---|---|
| `check-tor`, twice | ✅ 10.7 s and 8.8 s through Tor, direct 1.0 s later both times |
| From starting the app to the first page | ✅ 12.3 s, already direct; still direct after 15 s |
| Pages once connected (WebKit) | ✅ Apps' sign-in page 1.1 s, Box Desktop's 1.3 s |
| Speed once direct | ✅ 14.9 Mbit/s down; a small request 57 ms, at worst 86 ms |
| Speed while still on Tor | Not measured: it moved to direct too soon |

### Where the time through Tor goes

20 December 2026, a release build on the home network, with `check-tor`:

| `check-tor` | Runs | Connected | Typical | Slowest |
|---|---|---|---|---|
| One try from the start | 30 | 27 | 10.4 s | 15.4 s |
| Starting again when Tor is open (now) | 21 | 21 | 7.9 s | 11.0 s |

iroh keeps what waits for the relay for 3 s only. Tor takes longer, so the
first packets were lost and QUIC repeated them seconds later.
`connect_through` in `crates/link` starts again the moment Tor is open.

One run, 5.7 s in all:

| Step | Took |
|---|---|
| Tor reaches the onion service and its proxy opens | 4.1 s |
| The relay's web socket and sign-in | 0.9 s |
| The encrypted connection to the box | 0.7 s |

Use a release build: a debug build loads Tor's directory 2.3 s slower.
Just after the box's service restarts, its onion service is slower too.

## Removing the laptop app

20 December 2026, against a real box (`zoomriya --uninstall`, which every
uninstaller runs):

| Check | Result |
|---|---|
| Uninstall while paired, at home | ✅ The box forgot the laptop in 0.2 s; no folder of the app left |
| `zoomriya-laptop forget` | ✅ Forgotten here and on the box |
| Linux package script, with a test user (`linux/prerm.sh`) | ✅ Upgrade keeps everything; removal closes the app, the box forgets the laptop, the user's folders are gone |
| Through Tor, away from home | Not tried yet |
| `apt install` of the 0.1.0 `.deb` on a laptop | ✅ Installs; pairs; `zoomriya.localhost:7480` opens |
| `apt remove`, `dnf remove`, a real Mac and Windows PC | Not tried yet |

## The laptop app's window

27 December 2026, version 0.1.5, on a Linux desktop without tray icons and in
a test display:

| Check | Result |
|---|---|
| Opens a normal window; closing it quits | ✅ |
| Three dots: Pair with a box, or Unpair from this box when paired | ✅ English and French |
| Unpair, cancelled at the password | ✅ Nothing changes (the password window played by a stand-in) |
| Unpair while the box is unreachable | ✅ Forgotten here, after about 40 s |
| Package removed while paired | ✅ The box forgot the laptop; no folder, and no certificate from an earlier version, left |
| The system's own password window | Not tried yet |

## Laptop app on macOS and Windows

The CI job "Laptop app" builds both installers, for our own tests only: they
are not signed, so macOS and Windows warn when they are opened.

| Check | macOS | Windows |
|---|---|---|
| Installs without an admin password | DMG, to Applications | Installer, for this user only |
| The icon | Menu bar, light and dark; no Dock icon | System tray |
| Pairing at home | macOS asks to allow the local network; the box is found after Allow | Pairs with the firewall's question allowed, and refused |
| Open ZOOMRIYA, Open Box Desktop | Safari, Chrome, Firefox | Edge, Chrome, Firefox |
| Opening the app a second time | Opens ZOOMRIYA, one copy running | The same |
| Unpair from this box | Asks for Touch ID or the password, then forgets here and on the box: Box Desktop no longer lists the laptop | Asks for Windows Hello or the PIN, then the same |
| Certificates | The app adds none, and macOS asks for nothing after pairing | The same |
| The sandbox | Pairing, opening the browser and reconnecting all work in it | None |
| Uninstalling | Unpair, then drag it to the Trash | Settings › Apps › Uninstall: the box forgets the laptop; no `com.zoomriya.laptop` folder in `%APPDATA%` or `%LOCALAPPDATA%` |
| The laptop set to French | The menu and the window are in French | The same |
| After sleep, and on another network | Connects again by itself | The same |

## Connecting without Tor

27 December 2026, the laptop's client and connectd behind separate simulated
routers, no port open and **no Tor on either side**, introduced through a
pretend public server:

| Routers | Result |
|---|---|
| Ordinary; the box's changes the port; both change it | ✅ Direct in 1.6 to 2.2 s |
| The laptop's changes the port | ✅ Direct in 3.2 and 8.2 s |
| A new port for every destination on both sides, with IPv6 | ✅ Direct in 1.6 and 2.6 s |
| A new port for every destination, counting up, on one side; IPv4 only | ✅ Direct in 1.7 to 2.6 s, also with 60 other connections a second in the home |
| The same on both sides, or ports picked at random on either; IPv4 only | ❌ As expected: only the relay through Tor works |
| Ordinary, with the public servers turned off | ❌ As expected: nothing introduces them |
| The laptop not on the box's list; remote access off | ❌ As expected: refused |

The port a counting router uses, found on a real one: right 12 times of 12,
with 1 to 9 ports named (`cargo test -p zoomriya-punch on_this_network --
--ignored --nocapture`). The same on 29 December 2026.

### Between two real networks

29 December 2026, between two real networks: a box behind a home router that
uses a new port for every destination and counts up, and a Linux PC on a
phone's mobile data, with `check-nostr` (no Tor):

| Case | Before | With opening packets |
|---|---|---|
| IPv6 | Direct, 3 of 3, 3.1 to 3.3 s | ✅ Direct, 3 of 3, 3.3 to 3.4 s |
| IPv4 only | ❌ 0 of 3 | ✅ Direct, 6 of 6, 3.1 to 3.5 s |
| IPv4 only, roles swapped: the laptop behind the strict router | Not tried | ✅ Direct, 5 of 6 within 13 s, 3.6 to 7.1 s |

Why it failed: the box's first packet reached the mobile network before the PC
had sent anything. That network answered "port unreachable", and on the way
back the answer closed the opening in the home's network. Now the first
packets end after 5 routers (`crates/punch/src/opening.rs`), and full ones
follow once the other side has sent. Close the laptop app before such a test:
it has the same identity, and the box keeps to its connection.

## Guests' browsers

27 December 2026, on one computer:

| Check | Result |
|---|---|
| Chromium, Firefox and WebKit on the box's own network, through the public servers | ✅ Albums open and play |
| Chromium behind one simulated router, the box behind another, no port open: ordinary routers, routers that change the port (either side, both) | ✅ Direct, about 2 seconds |
| Routers that use a new port for every destination, IPv4 only | ❌ As expected; the page says so |
| The same routers, with IPv6 on both sides | ✅ Direct over IPv6 |

## Still to check

| Check | Needs |
|---|---|
| The checks signed in on a real box | A real box, signed in |
| A home with no direct path | A network where only Tor gets through |
| Bridges | A network that blocks Tor |
| The family's own name end to end | A real domain, its DNS server's TSIG key, Let's Encrypt |
| The guest port from outside | A router that opens it |
| A laptop away from home on a network that blocks Tor | The new app on the laptop, the new connectd on the box |
| Introductions in daily use: a few days, a Mac, a guest link | The new laptop app |
| A guest's browser between two real networks | A phone on mobile data |

## Finding the public IPv4 address

`cargo test -p zoomriya-punch` covers it, but for one test that changes the
network it runs in. It needs a network of its own, and takes about 30 seconds:

```sh
cargo test -p zoomriya-punch --no-run   # prints the test program's path
unshare -Urn <that path> iroh_keeps_its_socket --ignored
```
