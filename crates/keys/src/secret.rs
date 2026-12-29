//! The secret the box shares with its paired devices, by which they are
//! introduced to each other on public servers ([`crate::meet`]): 32 random
//! bytes the box makes once and gives each device at pairing. From it and the
//! day come the place to meet and the key that seals what is said there, so
//! only paired devices can find it or read it.

use data_encoding::BASE64URL_NOPAD;
use hkdf::Hkdf;
use sha2::Sha256;

use crate::KeyError;

/// Most addresses one side tells the other.
pub const MAX_ADDRS: usize = 8;

/// The shared secret.
#[derive(Clone, PartialEq, Eq)]
pub struct MeetSecret([u8; 32]);

impl std::fmt::Debug for MeetSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MeetSecret")
    }
}

/// The day number: whole days since 1970.
pub fn day(unix_seconds: u64) -> u64 {
    unix_seconds / 86_400
}

impl MeetSecret {
    /// A new secret.
    pub fn generate() -> Result<Self, KeyError> {
        let mut b = [0u8; 32];
        getrandom::fill(&mut b).map_err(|_| KeyError::Malformed)?;
        Ok(Self(b))
    }

    /// From its 32 bytes.
    pub fn from_bytes(b: [u8; 32]) -> Self {
        Self(b)
    }

    /// Its 32 bytes, for the box's own file.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.0
    }

    /// As text, for pairing.
    pub fn to_b64(&self) -> String {
        BASE64URL_NOPAD.encode(&self.0)
    }

    /// From text.
    pub fn from_b64(s: &str) -> Result<Self, KeyError> {
        let b = BASE64URL_NOPAD
            .decode(s.trim().as_bytes())
            .map_err(|_| KeyError::Malformed)?;
        Ok(Self(b.try_into().map_err(|_| KeyError::Malformed)?))
    }

    fn derive(&self, info: &[u8]) -> [u8; 32] {
        let mut out = [0u8; 32];
        Hkdf::<Sha256>::new(None, &self.0)
            .expand(info, &mut out)
            .unwrap_or_else(|_| unreachable!("32 bytes is a valid HKDF length"));
        out
    }

    /// Where the box looks on `day` for devices that want to connect
    /// ([`crate::meet`]).
    pub fn meet_topic(&self, day: u64) -> String {
        let mut info = b"zoomriya meet topic v1\0".to_vec();
        info.extend_from_slice(&day.to_be_bytes());
        data_encoding::HEXLOWER.encode(&self.derive(&info))
    }

    /// Seals what is said there.
    pub(crate) fn meet_key(&self) -> [u8; 32] {
        self.derive(b"zoomriya meet seal v1")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_place_to_meet_moves_every_day() {
        let s = MeetSecret::from_bytes([7; 32]);
        assert_eq!(s.meet_topic(20_000), s.meet_topic(20_000));
        assert_ne!(s.meet_topic(20_000), s.meet_topic(20_001));
        let other = MeetSecret::from_bytes([8; 32]);
        assert_ne!(s.meet_topic(20_000), other.meet_topic(20_000));
        assert_eq!(day(86_400 * 3 + 5), 3);
        // As text, for pairing.
        assert_eq!(MeetSecret::from_b64(&s.to_b64()), Ok(s));
    }
}
