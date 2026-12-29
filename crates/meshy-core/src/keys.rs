//! WireGuard keys, written as base64 like the `wg` tool does.

use std::fmt;
use std::str::FromStr;

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

const LEN: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not a key: expected 44 characters of base64")]
pub struct InvalidKey;

fn decode(text: &str) -> Result<Zeroizing<[u8; LEN]>, InvalidKey> {
    let bytes = Zeroizing::new(STANDARD.decode(text.trim()).map_err(|_| InvalidKey)?);
    let bytes: &[u8; LEN] = bytes.as_slice().try_into().map_err(|_| InvalidKey)?;
    Ok(Zeroizing::new(*bytes))
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicKey([u8; LEN]);

impl PublicKey {
    pub fn as_bytes(&self) -> &[u8; LEN] {
        &self.0
    }

    /// For URLs, where the usual form doesn't work because it can contain a slash
    pub fn to_url(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.0)
    }

    pub fn from_url(text: &str) -> Result<Self, InvalidKey> {
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| InvalidKey)?;
        bytes.try_into().map(Self).map_err(|_| InvalidKey)
    }
}

impl From<[u8; LEN]> for PublicKey {
    fn from(bytes: [u8; LEN]) -> Self {
        Self(bytes)
    }
}

impl FromStr for PublicKey {
    type Err = InvalidKey;
    fn from_str(text: &str) -> Result<Self, InvalidKey> {
        decode(text).map(|bytes| Self(*bytes))
    }
}

impl TryFrom<String> for PublicKey {
    type Error = InvalidKey;
    fn try_from(text: String) -> Result<Self, InvalidKey> {
        text.parse()
    }
}

impl From<PublicKey> for String {
    fn from(key: PublicKey) -> Self {
        key.to_string()
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&STANDARD.encode(self.0))
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// A private key. Printing it with `{:?}` doesn't reveal it, and it's wiped from memory
/// when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretKey(Zeroizing<[u8; LEN]>);

impl SecretKey {
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = Zeroizing::new([0; LEN]);
        getrandom::fill(bytes.as_mut())?;
        Ok(Self(bytes))
    }

    pub fn public(&self) -> PublicKey {
        let secret = x25519_dalek::StaticSecret::from(*self.0);
        PublicKey(x25519_dalek::PublicKey::from(&secret).to_bytes())
    }

    pub fn as_bytes(&self) -> &[u8; LEN] {
        &self.0
    }

    /// A value that only the owners of the two private keys can calculate. `None` for a
    /// weak public key, which gives a value that anyone knows.
    pub fn agree(&self, other: &PublicKey) -> Option<Zeroizing<[u8; LEN]>> {
        let secret = x25519_dalek::StaticSecret::from(*self.0);
        let shared = secret.diffie_hellman(&x25519_dalek::PublicKey::from(other.0));
        shared
            .was_contributory()
            .then(|| Zeroizing::new(shared.to_bytes()))
    }

    /// The text form, for the key file only. Never log it.
    pub fn reveal(&self) -> Zeroizing<String> {
        Zeroizing::new(STANDARD.encode(*self.0))
    }
}

impl FromStr for SecretKey {
    type Err = InvalidKey;
    fn from_str(text: &str) -> Result<Self, InvalidKey> {
        decode(text).map(Self)
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey(hidden)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The key pair of Alice in RFC 7748, section 6.1
    const SECRET: &str = "dwdtCnMYpX08FsFyUbJmRd9ML4frwJkqsXf7pR25LCo=";
    const PUBLIC: &str = "hSDwCYkwp1R0i33ctD73Wg2/Og0mOBr066SpjqqbTmo=";

    #[test]
    fn public_key_matches_the_secret() {
        let secret: SecretKey = SECRET.parse().unwrap();
        assert_eq!(secret.public().to_string(), PUBLIC);
        assert_eq!(secret.public().as_bytes()[0], 0x85);
        assert_eq!(secret.as_bytes()[0], 0x77);
    }

    #[test]
    fn text_forms_survive_a_round_trip() {
        let secret = SecretKey::generate().unwrap();
        assert_eq!(secret.reveal().parse::<SecretKey>().unwrap(), secret);
        let json = serde_json::to_string(&secret.public()).unwrap();
        assert_eq!(
            serde_json::from_str::<PublicKey>(&json).unwrap(),
            secret.public()
        );
        let bytes = *secret.public().as_bytes();
        assert_eq!(PublicKey::from(bytes), secret.public());
    }

    #[test]
    fn generated_keys_differ() {
        assert_ne!(
            SecretKey::generate().unwrap(),
            SecretKey::generate().unwrap()
        );
    }

    #[test]
    fn both_sides_agree_on_a_value() {
        // Bob, and the value they share, from the same section
        let bob = "XasIfmJKikt54X+Lg4AO5m87sSkmGLb9HC+LJ/+I4Os=";
        let bob: SecretKey = bob.parse().unwrap();
        let alice: SecretKey = SECRET.parse().unwrap();
        let shared = alice.agree(&bob.public()).unwrap();
        assert_eq!(shared[..4], [0x4a, 0x5d, 0x9d, 0x5b]);
        assert_eq!(bob.agree(&alice.public()).unwrap(), shared);
        assert_eq!(alice.agree(&PublicKey([0; LEN])), None);
    }

    #[test]
    fn keys_fit_in_urls() {
        let key = PublicKey([0xff; LEN]);
        assert!(key.to_string().contains('/'));
        assert!(!key.to_url().contains(['/', '+', '=']));
        assert_eq!(PublicKey::from_url(&key.to_url()), Ok(key));
        for bad in ["", "abcd", &key.to_string()] {
            assert_eq!(PublicKey::from_url(bad), Err(InvalidKey));
        }
    }

    #[test]
    fn a_trailing_newline_is_fine() {
        assert!(format!("{SECRET}\n").parse::<SecretKey>().is_ok());
    }

    #[test]
    fn bad_keys_are_rejected() {
        for bad in ["", "hello", "aGVsbG8=", &PUBLIC[1..]] {
            assert_eq!(bad.parse::<PublicKey>(), Err(InvalidKey), "{bad}");
            assert_eq!(bad.parse::<SecretKey>(), Err(InvalidKey), "{bad}");
        }
        assert!(serde_json::from_str::<PublicKey>("\"x\"").is_err());
    }

    #[test]
    fn debug_output_hides_only_the_secret() {
        let secret: SecretKey = SECRET.parse().unwrap();
        assert_eq!(format!("{secret:?}"), "SecretKey(hidden)");
        assert_eq!(format!("{:?}", secret.public()), PUBLIC);
    }
}
