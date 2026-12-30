# Security model

Part of [ZOOMRIYA Connect](../README.md), the Direct+ design.

To report a security problem, see [SECURITY.md](../SECURITY.md). Please never
use a public issue.

The idea is simple: the box decides who gets in, from its own list, and
nothing between a device and the box can read what passes. There is no
ZOOMRIYA server to trust, break into, or switch off.

## What protects what

| Threat | Protection |
|---|---|
| A stranger connects to the box | Every connection and every stream is checked against the box's device list; others are closed |
| A stranger uses the box's relay | The relay lets in only the box and paired devices, each proving its key |
| Someone on the path reads or changes traffic | iroh's QUIC with TLS 1.3, keyed to both ends' keys, pinned at pairing |
| Tor relays watch | They see an onion service in use; inside Tor's encryption is iroh's |
| A STUN server lies about the public address | Eight servers of eight companies are asked, and most must agree; an address alone lets nobody in |
| A pairing code is overheard or guessed | Phone codes are long secrets in a QR code, shown on the box; laptop codes are short but never sent (SPAKE2), give three tries, and expire in ten minutes |
| A device is lost | An admin removes it in Box Desktop; it is cut off at once |
| Away access is not wanted | Box Desktop › Remote access › off: home network only, at once |
| A program on the laptop reaches the box | The laptop app listens on loopback only, answers only its two names, and needs a cookie set by a one-time link from the app |
| A web page on the laptop rebinds DNS | Only `zoomriya.localhost:7480` and `zoomriyabox.localhost:7480` are answered |
| Guests see family data | Their port (TCP 8443) is open only while the family has its own name and remote access is on. It serves the album viewer and its guest API only; the box checks this from outside through Tor |
| A guest's browser asks for more than the album | Requests pass only to the gateway's guests-only site, and only to Photos' guest API; the link's code and its end date are checked there |
| The Nostr servers watch or change messages | They see sealed messages from throwaway keys, under topics that change daily, and the addresses of the box and of the device or guest. A changed message does not open. A device's connection is checked against the keys from pairing, a guest's against the certificate inside the sealed messages |
| A removed device, or a stranger, asks the box to connect | The offer is signed with the device's link key and the box checks its list: no answer. At most 40 offers a minute are answered |
| The website with the viewer page is changed by an attacker | It could read the links opened on it from then on, and so those albums. It holds nothing itself, and paired devices never use it |
| Someone gets a certificate for the family's own name | A CAA record limited to the box's account (Box Desktop shows it); the box reads the certificate logs daily and warns of certificates it did not ask for |

## Keys

| Key | Where | Leaves it |
|---|---|---|
| Box key (Ed25519) | The box | Never; devices pin its public half |
| Device's link key (Ed25519) | The device | Never |
| Device key (P-256) | The device; the keychain or secure hardware later | Never; it vouches for the link key at pairing |
| Secret for introductions | The box, and each paired device its own | Made for that device from the box's own secret; given at pairing, inside the encrypted connection. A removed device's opens nothing |
| Guest key (X25519) | The box | Never; guest links carry its public half |
| Onion service key | The box (`tor/`) | Never |
| Own name's DNS key (TSIG) | The box (`names.json`, connectd only) | Never; Box Desktop never shows it again |
| Certificate key | The box | Never; the gateway reads it to serve HTTPS |

## Limits

| Limit | |
|---|---|
| Whoever controls the family's DNS | Can point the name elsewhere and get a certificate; the CAA record and the log watch help, the apps are unaffected (they pin the box key) |
| A device removed while connected through the relay | Keeps its relay connection until it drops, but the box refuses its QUIC connections, so it reaches nothing |
| Networks that allow only approved websites | Nothing gets through; mobile data is the answer |

Data on the box is unchanged by any of this; see zoomriya-os
docs/design.md for the box itself.
