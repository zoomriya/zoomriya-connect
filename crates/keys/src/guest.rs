//! Guests in a browser reach the box with no account and no pairing: the link
//! they were given holds the box's guest key. Offers and answers cross public
//! servers, so they are sealed: only the box can open an offer, and only the
//! guest who made it can open the answer.
//!
//! | | |
//! |---|---|
//! | The guest key | X25519, the box's own, for guests only. Its public half is in every guest link and nowhere else |
//! | An offer | A new X25519 key each time, then ChaCha20-Poly1305 under HKDF-SHA256 of the shared secret |
//! | An answer | Under a second key from the same secret, so opening it proves the box made it |
//! | The topic | HMAC-SHA256 of the day, under the public guest key: only link holders know where to look, and two days cannot be linked |

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit,
    aead::{Aead, Payload},
};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

use crate::KeyError;

const OFFER: &[u8] = b"zoomriya guest offer v1";
const ANSWER: &[u8] = b"zoomriya guest answer v1";
const TOPIC: &[u8] = b"zoomriya guest topic v1";
const ANSWER_TOPIC: &[u8] = b"zoomriya guest answer topic v1";
/// The guest's new key, then the nonce.
const OFFER_HEAD: usize = 32 + 12;

/// The box's guest key.
#[derive(Clone)]
pub struct GuestKey(StaticSecret);

impl std::fmt::Debug for GuestKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GuestKey")
    }
}

/// An offer the box opened, and what it needs to answer.
pub struct Opened {
    /// What the guest sent.
    pub message: Vec<u8>,
    /// Where the guest waits for the answer.
    pub topic: String,
    key: [u8; 32],
    guest: [u8; 32],
}

impl std::fmt::Debug for Opened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Opened")
    }
}

impl GuestKey {
    /// From its 32 bytes.
    pub fn from_bytes(b: [u8; 32]) -> Self {
        Self(StaticSecret::from(b))
    }

    /// Its 32 bytes, to keep.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0.to_bytes()
    }

    /// The public half, for links.
    pub fn public_b64(&self) -> String {
        BASE64URL_NOPAD.encode(PublicKey::from(&self.0).as_bytes())
    }

    /// Where guests leave offers on `day` (days since 1970).
    pub fn topic(&self, day: u64) -> String {
        topic(PublicKey::from(&self.0).as_bytes(), day)
    }

    /// Opens an offer; `None` when it is not for this box.
    pub fn open(&self, sealed: &str) -> Option<Opened> {
        let b = BASE64URL_NOPAD.decode(sealed.as_bytes()).ok()?;
        let (head, body) = b.split_at_checked(OFFER_HEAD)?;
        let guest: [u8; 32] = head[..32].try_into().ok()?;
        let shared = self.0.diffie_hellman(&PublicKey::from(guest));
        if !shared.was_contributory() {
            return None;
        }
        let public = PublicKey::from(&self.0);
        let keys = Keys::new(shared.as_bytes(), &guest, public.as_bytes()).ok()?;
        let nonce: [u8; 12] = head[32..].try_into().ok()?;
        let message = ChaCha20Poly1305::new(&keys.offer.into())
            .decrypt(
                &nonce.into(),
                Payload {
                    msg: body,
                    aad: &guest,
                },
            )
            .ok()?;
        Some(Opened {
            message,
            topic: keys.answer_topic,
            key: keys.answer,
            guest,
        })
    }
}

impl Opened {
    /// Seals the answer for the guest who made this offer.
    pub fn answer(&self, message: &[u8]) -> Result<String, KeyError> {
        let mut nonce = [0u8; 12];
        getrandom::fill(&mut nonce).map_err(|_| KeyError::Malformed)?;
        let sealed = ChaCha20Poly1305::new(&self.key.into())
            .encrypt(
                &nonce.into(),
                Payload {
                    msg: message,
                    aad: &self.guest,
                },
            )
            .map_err(|_| KeyError::Malformed)?;
        Ok(BASE64URL_NOPAD.encode(&[&nonce[..], &sealed].concat()))
    }
}

struct Keys {
    offer: [u8; 32],
    answer: [u8; 32],
    answer_topic: String,
}

impl Keys {
    fn new(shared: &[u8; 32], guest: &[u8; 32], public: &[u8; 32]) -> Result<Self, KeyError> {
        let h = Hkdf::<Sha256>::new(Some(&[&guest[..], public].concat()), shared);
        let key = |label: &[u8]| {
            let mut out = [0u8; 32];
            h.expand(label, &mut out).map_err(|_| KeyError::Malformed)?;
            Ok::<_, KeyError>(out)
        };
        Ok(Self {
            offer: key(OFFER)?,
            answer: key(ANSWER)?,
            answer_topic: HEXLOWER.encode(&key(ANSWER_TOPIC)?),
        })
    }
}

fn topic(public: &[u8; 32], day: u64) -> String {
    // An HMAC key may have any length.
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(public) else {
        unreachable!("HMAC takes any key")
    };
    mac.update(TOPIC);
    mac.update(&day.to_be_bytes());
    HEXLOWER.encode(&mac.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a guest's browser does (the viewer page).
    fn seal(public_b64: &str, guest: [u8; 32], nonce: [u8; 12], msg: &[u8]) -> (String, Keys) {
        let public: [u8; 32] = BASE64URL_NOPAD
            .decode(public_b64.as_bytes())
            .expect("b64")
            .try_into()
            .expect("32");
        let secret = StaticSecret::from(guest);
        let mine = PublicKey::from(&secret);
        let shared = secret.diffie_hellman(&PublicKey::from(public));
        let keys = Keys::new(shared.as_bytes(), mine.as_bytes(), &public).expect("keys");
        let sealed = ChaCha20Poly1305::new(&keys.offer.into())
            .encrypt(
                &nonce.into(),
                Payload {
                    msg,
                    aad: mine.as_bytes(),
                },
            )
            .expect("seal");
        (
            BASE64URL_NOPAD.encode(&[&mine.as_bytes()[..], &nonce, &sealed].concat()),
            keys,
        )
    }

    #[test]
    fn only_the_box_opens_an_offer_and_only_the_guest_the_answer() {
        let boxkey = GuestKey::from_bytes([7; 32]);
        let (offer, keys) = seal(&boxkey.public_b64(), [9; 32], [1; 12], b"hello");
        let opened = boxkey.open(&offer).expect("opened");
        assert_eq!(opened.message, b"hello");
        assert_eq!(opened.topic, keys.answer_topic);
        assert!(GuestKey::from_bytes([8; 32]).open(&offer).is_none());

        let answer = opened.answer(b"welcome").expect("answer");
        let raw = BASE64URL_NOPAD.decode(answer.as_bytes()).expect("b64");
        let nonce: [u8; 12] = raw[..12].try_into().expect("nonce");
        let msg = ChaCha20Poly1305::new(&keys.answer.into()).decrypt(
            &nonce.into(),
            Payload {
                msg: &raw[12..],
                aad: &opened.guest,
            },
        );
        assert_eq!(msg.expect("open"), b"welcome");
        assert!(boxkey.open(&answer).is_none());
    }

    #[test]
    fn bad_offers_are_refused() {
        let boxkey = GuestKey::from_bytes([7; 32]);
        let (offer, _) = seal(&boxkey.public_b64(), [9; 32], [1; 12], b"hello");
        let mut changed = BASE64URL_NOPAD.decode(offer.as_bytes()).expect("b64");
        *changed.last_mut().expect("last") ^= 1;
        for bad in [
            String::new(),
            "!".into(),
            offer[..40].to_string(),
            BASE64URL_NOPAD.encode(&changed),
            // A key that gives everybody the same shared secret.
            BASE64URL_NOPAD.encode(&[0u8; 80]),
        ] {
            assert!(boxkey.open(&bad).is_none());
        }
    }

    /// The same numbers are in the viewer's test: both must agree.
    #[test]
    fn agrees_with_the_viewer() {
        let boxkey = GuestKey::from_bytes([7; 32]);
        let (offer, keys) = seal(&boxkey.public_b64(), [9; 32], [1; 12], b"hello");
        assert_eq!(
            boxkey.public_b64(),
            "E75P6uryBMf9M1j8nAByGIHRdCeBKCJ-xnTzf3_pe20"
        );
        assert_eq!(
            boxkey.topic(20_000),
            "fa8a1ec63c45757fd4658c859837b478b842f09cfff96d31d6b6459751c9658d"
        );
        assert_eq!(
            offer,
            "V9tLNZ8jrl4Ubk4lEgVnBHIlBjSMFQwUdT0Mkz0E1CEBAQEBAQEBAQEBAQEiLe1BezpG6HiELYHh6t3FR2PHNEs"
        );
        assert_eq!(
            keys.answer_topic,
            "722af44bcc1fa237200e9080a2e53bcd80b65497b660832e56147da8ed3b32a1"
        );
        assert_ne!(boxkey.topic(20_000), boxkey.topic(20_001));
    }
}
