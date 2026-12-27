//! What a paired device and the box say to each other over public servers
//! when they are not connected yet: each its addresses, so both can punch.
//!
//! | Message | Topic | Sealed | Also |
//! |---|---|---|---|
//! | [`Offer`], from the device | Derived from the record secret and the day | With a key from the record secret | Signed with the device's link key, for this box |
//! | [`Answer`], from the box | Random, named in the offer | The same key, tied to that topic | |
//!
//! Only the box and its paired devices have the record secret, so nobody
//! else can find, read or write either. A device taken off the list still has
//! it, so the box checks the signature and its list; and connecting needs the
//! link key all the same.

use std::net::SocketAddr;

use chacha20poly1305::{
    ChaCha20Poly1305, KeyInit, Nonce,
    aead::{Aead, Payload},
};
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use iroh_base::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};

use crate::{
    KeyError,
    record::{MAX_ADDRS, RecordSecret},
};

/// Most guessed addresses in one message.
pub const MAX_GUESSED: usize = 24;

const OFFER: &[u8] = b"zoomriya meet offer v1";
const ANSWER: &[u8] = b"zoomriya meet answer v1";

/// A device asks the box to connect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// When it was made, in seconds since 1970.
    pub time: u64,
    /// The device's link key.
    pub device: PublicKey,
    /// Where the device is.
    pub addrs: Vec<SocketAddr>,
    /// Where it may be too, behind a strict router: one of these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guessed: Vec<SocketAddr>,
    /// The topic for the box's answer.
    pub answer: String,
}

/// The box's answer: it is punching towards the device now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    /// Where the box is.
    pub addrs: Vec<SocketAddr>,
    /// Where it may be too, for this device only, behind a strict router:
    /// one of these.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guessed: Vec<SocketAddr>,
}

#[derive(Serialize, Deserialize)]
struct Signed {
    offer: String,
    sig: String,
}

fn signed_bytes(box_key: &PublicKey, offer: &str) -> Vec<u8> {
    [OFFER, box_key.as_bytes(), offer.as_bytes()].concat()
}

/// A new random topic, for an answer.
pub fn new_topic() -> Result<String, KeyError> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|_| KeyError::Malformed)?;
    Ok(HEXLOWER.encode(&b))
}

fn seal(s: &RecordSecret, aad: &[u8], plain: &[u8]) -> Result<String, KeyError> {
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).map_err(|_| KeyError::Malformed)?;
    let sealed = ChaCha20Poly1305::new(&s.meet_key().into())
        .encrypt(&Nonce::from(nonce), Payload { msg: plain, aad })
        .map_err(|_| KeyError::Malformed)?;
    Ok(BASE64URL_NOPAD.encode(&[&nonce[..], &sealed].concat()))
}

fn open(s: &RecordSecret, aad: &[u8], sealed: &str) -> Result<Vec<u8>, KeyError> {
    let b = BASE64URL_NOPAD
        .decode(sealed.as_bytes())
        .map_err(|_| KeyError::Malformed)?;
    let (nonce, msg) = b.split_first_chunk().ok_or(KeyError::Malformed)?;
    ChaCha20Poly1305::new(&s.meet_key().into())
        .decrypt(&Nonce::from(*nonce), Payload { msg, aad })
        .map_err(|_| KeyError::BadSignature)
}

impl Offer {
    /// Signs it with the device's link key for the box, and seals it.
    pub fn seal(
        &self,
        secret: &RecordSecret,
        link: &SecretKey,
        box_key: &PublicKey,
    ) -> Result<String, KeyError> {
        let offer = serde_json::to_string(self).map_err(|_| KeyError::Malformed)?;
        let sig = link.sign(&signed_bytes(box_key, &offer));
        let sig = BASE64URL_NOPAD.encode(&sig.to_bytes());
        let all = serde_json::to_vec(&Signed { offer, sig }).map_err(|_| KeyError::Malformed)?;
        seal(secret, OFFER, &all)
    }

    /// Opens an offer, and checks that the device it names made it.
    pub fn open(
        sealed: &str,
        secret: &RecordSecret,
        box_key: &PublicKey,
    ) -> Result<Self, KeyError> {
        let s: Signed = serde_json::from_slice(&open(secret, OFFER, sealed)?)
            .map_err(|_| KeyError::Malformed)?;
        let mut offer: Self = serde_json::from_str(&s.offer).map_err(|_| KeyError::Malformed)?;
        let sig: [u8; 64] = BASE64URL_NOPAD
            .decode(s.sig.as_bytes())
            .ok()
            .and_then(|b| b.try_into().ok())
            .ok_or(KeyError::Malformed)?;
        offer
            .device
            .verify(
                &signed_bytes(box_key, &s.offer),
                &Signature::from_bytes(&sig),
            )
            .map_err(|_| KeyError::BadSignature)?;
        let topic = offer.answer.as_bytes();
        if topic.len() != 64 || !topic.iter().all(u8::is_ascii_hexdigit) {
            return Err(KeyError::Malformed);
        }
        offer.addrs.truncate(MAX_ADDRS);
        offer.guessed.truncate(MAX_GUESSED);
        Ok(offer)
    }
}

impl Answer {
    /// Seals it for whoever asked for an answer at `topic`.
    pub fn seal(&self, secret: &RecordSecret, topic: &str) -> Result<String, KeyError> {
        let plain = serde_json::to_vec(self).map_err(|_| KeyError::Malformed)?;
        seal(secret, &[ANSWER, topic.as_bytes()].concat(), &plain)
    }

    /// Opens the answer to the offer that named `topic`.
    pub fn open(sealed: &str, secret: &RecordSecret, topic: &str) -> Result<Self, KeyError> {
        let plain = open(secret, &[ANSWER, topic.as_bytes()].concat(), sealed)?;
        let mut a: Self = serde_json::from_slice(&plain).map_err(|_| KeyError::Malformed)?;
        a.addrs.truncate(MAX_ADDRS);
        a.guessed.truncate(MAX_GUESSED);
        Ok(a)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_device_itself_can_offer_and_only_to_its_box() {
        let secret = RecordSecret::generate().expect("secret");
        let (box_key, link, other) = (
            SecretKey::from_bytes(&[1; 32]),
            SecretKey::from_bytes(&[2; 32]),
            SecretKey::from_bytes(&[3; 32]),
        );
        let offer = Offer {
            time: 1_800_000_000,
            device: link.public(),
            addrs: vec!["203.0.113.7:4000".parse().expect("address")],
            guessed: Vec::new(),
            answer: new_topic().expect("topic"),
        };
        let at =
            |s: &str, secret: &RecordSecret, b: &SecretKey| Offer::open(s, secret, &b.public());
        let sealed = offer.seal(&secret, &link, &box_key.public()).expect("seal");
        assert_eq!(at(&sealed, &secret, &box_key), Ok(offer.clone()));
        // Another box, another secret, another device pretending.
        assert!(at(&sealed, &secret, &other).is_err());
        let stranger = RecordSecret::generate().expect("secret");
        assert!(at(&sealed, &stranger, &box_key).is_err());
        let forged = offer
            .seal(&secret, &other, &box_key.public())
            .expect("seal");
        assert_eq!(at(&forged, &secret, &box_key), Err(KeyError::BadSignature));

        let answer = Answer {
            addrs: vec!["[2001:db8::1]:443".parse().expect("address")],
            guessed: vec!["203.0.113.8:4001".parse().expect("address"); MAX_GUESSED],
        };
        let sealed = answer.seal(&secret, &offer.answer).expect("seal");
        assert_eq!(
            Answer::open(&sealed, &secret, &offer.answer),
            Ok(answer.clone())
        );
        assert!(Answer::open(&sealed, &secret, &new_topic().expect("topic")).is_err());
    }

    #[test]
    fn the_topic_moves_every_day() {
        let s = RecordSecret::from_bytes([7; 32]);
        assert_eq!(s.meet_topic(20_000).len(), 64);
        assert_ne!(s.meet_topic(20_000), s.meet_topic(20_001));
    }
}
