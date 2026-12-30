//! What devices and the hub say to each other, over HTTP with JSON.
//!
//! | Request | Body | Answer |
//! |---|---|---|
//! | `POST /v1/members` | [`Join`] | [`Node`], the new member |
//! | `GET /v1/network` | | [`Current`], as the caller sees it |
//! | `PUT /v1/members/{key}/report` | [`Report`] | nothing |
//! | `PUT /v1/members/{key}/services` | [`Offers`](crate::services::Offers) | nothing |
//! | `PUT /v1/members/{key}/traffic` | [`Traffic`](crate::traffic::Traffic) | nothing |
//! | `DELETE /v1/members/{key}` | | nothing |
//!
//! Anything that goes wrong is answered with a [`Problem`]. All requests except joining
//! need an [`authorization`]. Devices tell their version with `User-Agent: meshy/1.2.3`.

use std::fmt;
use std::str::FromStr;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::config::Mesh;
#[cfg(doc)]
use crate::config::Node;
use crate::keys::{PublicKey, SecretKey};
use crate::os::Networks;
use crate::services::{Run, Service, ServiceReport};
use crate::settings::Settings;

/// Bytes that must not get into logs. They are written as base64 that fits in URLs, and
/// comparing them takes the same time wherever they differ.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hidden<const N: usize>([u8; N]);

/// Lets one device join, once
pub type InviteSecret = Hidden<16>;
/// A random value, to notice when something old is sent again
pub type Nonce = Hidden<16>;
/// Shows that the sender has a private key, without revealing it
pub type Proof = Hidden<32>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("expected base64 of another length")]
pub struct InvalidHidden;

impl InviteSecret {
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)?;
        Ok(Self(bytes))
    }

    /// Enough to recognize the secret, but not to join with it
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.0).into()
    }
}

impl<const N: usize> PartialEq for Hidden<N> {
    fn eq(&self, other: &Self) -> bool {
        self.0.ct_eq(&other.0).into()
    }
}

impl<const N: usize> Eq for Hidden<N> {}

impl<const N: usize> fmt::Debug for Hidden<N> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("(hidden)")
    }
}

impl<const N: usize> TryFrom<String> for Hidden<N> {
    type Error = InvalidHidden;
    fn try_from(text: String) -> Result<Self, InvalidHidden> {
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| InvalidHidden)?;
        bytes.try_into().map(Self).map_err(|_| InvalidHidden)
    }
}

impl<const N: usize> From<Hidden<N>> for String {
    fn from(hidden: Hidden<N>) -> Self {
        URL_SAFE_NO_PAD.encode(hidden.0)
    }
}

/// HMAC-SHA256 with the value that the two keys share. `None` if the other key is weak.
fn prove(own: &SecretKey, other: &PublicKey, label: &str, parts: &[&[u8]]) -> Option<Proof> {
    let shared = own.agree(other)?;
    // HMAC fills up short keys with zeros anyway. A full block can't have a wrong length.
    let mut block = zeroize::Zeroizing::new([0; 64]);
    for (to, from) in block.iter_mut().zip(shared.iter()) {
        *to = *from;
    }
    let mut mac = Hmac::<Sha256>::new((&*block).into());
    for part in [label.as_bytes()].iter().chain(parts) {
        // With the length, bytes can't move from one part to the next
        mac.update(&(part.len() as u64).to_be_bytes());
        mac.update(part);
    }
    Some(Hidden(mac.finalize().into_bytes().into()))
}

/// Everything a new device has to know. As text it's one word, to be scanned or pasted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    /// Where the hub is, without a slash at the end
    pub url: String,
    pub hub: PublicKey,
    pub secret: InviteSecret,
}

/// In front of the text form in QR codes, so that a phone opens the app
pub const JOIN_LINK: &str = "meshy://join/";

/// First byte of the text form, to tell later formats apart
const INVITE_VERSION: u8 = 1;
const CHECKSUM: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InvalidInvite {
    #[error("this isn't a complete invite, copy it again")]
    Damaged,
    #[error("this invite needs a newer version of little-meshy")]
    Newer,
}

impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut bytes = vec![INVITE_VERSION];
        bytes.extend(self.hub.as_bytes());
        bytes.extend(self.secret.0);
        bytes.extend(self.url.as_bytes());
        // Notices when something is missing, which would otherwise look like another URL
        let sum = Sha256::digest(&bytes);
        bytes.extend(sum.iter().take(CHECKSUM));
        f.write_str(&URL_SAFE_NO_PAD.encode(bytes))
    }
}

impl FromStr for Invite {
    type Err = InvalidInvite;
    fn from_str(text: &str) -> Result<Self, InvalidInvite> {
        let text = text.trim();
        let text = text.strip_prefix(JOIN_LINK).unwrap_or(text);
        let bytes = URL_SAFE_NO_PAD.decode(text).ok();
        let bytes = bytes.ok_or(InvalidInvite::Damaged)?;
        let (rest, sum) = bytes
            .split_last_chunk::<CHECKSUM>()
            .ok_or(InvalidInvite::Damaged)?;
        if !Sha256::digest(rest).starts_with(sum) {
            return Err(InvalidInvite::Damaged);
        }
        let parts = || {
            let (version, rest) = rest.split_first()?;
            let (hub, rest) = rest.split_first_chunk::<32>()?;
            let (secret, url) = rest.split_first_chunk::<16>()?;
            Some((*version, *hub, *secret, std::str::from_utf8(url).ok()?))
        };
        match parts() {
            Some((INVITE_VERSION, hub, secret, url)) => Ok(Self {
                url: url.to_owned(),
                hub: hub.into(),
                secret: Hidden(secret),
            }),
            // Intact, so it was written by a version that does it differently
            _ => Err(InvalidInvite::Newer),
        }
    }
}

/// The hub this device belongs to. Kept after joining, instead of the invite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Membership {
    pub url: String,
    pub hub: PublicKey,
}

impl From<Invite> for Membership {
    fn from(Invite { url, hub, .. }: Invite) -> Self {
        Self { url, hub }
    }
}

/// Sent to join
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Join {
    pub secret: InviteSecret,
    pub key: PublicKey,
    pub proof: Proof,
}

/// Binds the proof to this invite and hub. The secret works only once, so nobody can use
/// the proof again.
fn prove_join(
    own: &SecretKey,
    other: &PublicKey,
    invite: &Invite,
    device: &PublicKey,
) -> Option<Proof> {
    let parts: [&[u8]; 4] = [
        &invite.secret.0,
        device.as_bytes(),
        invite.hub.as_bytes(),
        invite.url.as_bytes(),
    ];
    prove(own, other, "meshy join v1", &parts)
}

impl Join {
    /// `None` if the invite holds a weak key, so it isn't from a real hub
    pub fn new(invite: &Invite, own: &SecretKey) -> Option<Self> {
        let key = own.public();
        Some(Self {
            proof: prove_join(own, &invite.hub, invite, &key)?,
            secret: invite.secret.clone(),
            key,
        })
    }

    /// For the hub: whether the sender has the private key that belongs to `self.key`
    pub fn is_proven(&self, hub: &SecretKey, url: &str) -> bool {
        let invite = Invite {
            url: url.to_owned(),
            hub: hub.public(),
            secret: self.secret.clone(),
        };
        prove_join(hub, &self.key, &invite, &self.key).is_some_and(|proof| proof == self.proof)
    }
}

const SCHEME: &str = "Bearer ";

fn token(own: &SecretKey, other: &PublicKey) -> Option<Proof> {
    prove(own, other, "meshy api token v1", &[])
}

/// The `Authorization` header of a member: who it is, and a token only it and the hub can
/// calculate. `None` if the hub's key is weak. Never log it.
pub fn authorization(own: &SecretKey, hub: &PublicKey) -> Option<String> {
    let token = String::from(token(own, hub)?);
    Some(format!("{SCHEME}{}.{token}", own.public().to_url()))
}

/// For the hub: who sent this header, if the token is right. Doesn't say whether it's a
/// member.
pub fn authenticate(header: &str, hub: &SecretKey) -> Option<PublicKey> {
    let (key, sent) = header.strip_prefix(SCHEME)?.split_once('.')?;
    let key = PublicKey::from_url(key).ok()?;
    let sent = Proof::try_from(sent.to_owned()).ok()?;
    (token(hub, &key)? == sent).then_some(key)
}

/// Shows one member that something comes from another one, for services. Whoever has either
/// private key calculates the same, so both have to be named in the order of who says it to whom.
pub(crate) fn prove_member(
    own: &SecretKey,
    other: &PublicKey,
    [from, to]: [&PublicKey; 2],
    service: &str,
    said: &[&[u8]],
) -> Option<Proof> {
    let mut parts: Vec<&[u8]> = vec![from.as_bytes(), to.as_bytes(), service.as_bytes()];
    parts.extend(said);
    prove(own, other, "meshy service v1", &parts)
}

/// What a member should be doing
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Current {
    pub mesh: Mesh,
    pub settings: Settings,
    /// For the [`Report`]. Not calculated by the device, because an older one ignores
    /// settings it doesn't know yet.
    pub settings_id: String,
    /// Services that others can use, whether or not they can be reached right now
    #[serde(default)]
    pub services: Vec<Service>,
    /// What this device should run. Everything else should be off.
    #[serde(default)]
    pub run: Vec<Run>,
    /// Which offers of this device the hub has. If it's not the current ones, it wants them.
    #[serde(default)]
    pub offers_id: Option<String>,
}

/// What a member is doing
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Report {
    /// The [`Current::settings_id`] of the newest settings it has tried
    pub settings: String,
    /// Why it couldn't use them. It keeps running with the ones before.
    pub problem: Option<String>,
    /// Those that aren't off
    #[serde(default)]
    pub services: Vec<ServiceReport>,
    #[serde(default)]
    pub networks: Networks,
}

/// Why a request failed, as described in RFC 9457
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Problem {
    pub status: u16,
    pub title: String,
    pub detail: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::secret;

    const URL: &str = "https://mesh.example.com";

    fn invite() -> Invite {
        Invite {
            url: URL.into(),
            hub: secret(1).public(),
            secret: Hidden([7; 16]),
        }
    }

    #[test]
    fn invites_survive_a_round_trip() {
        let text = invite().to_string();
        assert_eq!(text.parse(), Ok(invite()));
        assert_eq!(format!(" {text}\n").parse(), Ok(invite()));
        assert_eq!(format!("{JOIN_LINK}{text}").parse(), Ok(invite()));
        assert!(text.len() < 110, "{} characters", text.len());

        let membership = Membership::from(invite());
        assert_eq!(membership.url, URL);
        assert_eq!(membership.hub, secret(1).public());
    }

    #[test]
    fn incomplete_invites_are_noticed() {
        let text = invite().to_string();
        for bad in ["", "hello world", &text[4..], &text[..text.len() - 4]] {
            assert_eq!(bad.parse::<Invite>(), Err(InvalidInvite::Damaged), "{bad}");
        }
    }

    #[test]
    fn invites_of_later_versions_are_told_apart() {
        for mut bytes in [vec![], vec![INVITE_VERSION + 1; 60]] {
            let sum = Sha256::digest(&bytes);
            bytes.extend(&sum[..CHECKSUM]);
            let text = URL_SAFE_NO_PAD.encode(bytes);
            assert_eq!(text.parse::<Invite>(), Err(InvalidInvite::Newer));
        }
    }

    #[test]
    fn secrets_are_random_and_hidden() {
        let secret = InviteSecret::generate().unwrap();
        assert_ne!(secret, InviteSecret::generate().unwrap());
        assert_ne!(secret.hash()[..16], secret.0);
        assert_eq!(format!("{secret:?}"), "(hidden)");
        assert!(!format!("{:?}", invite()).contains(&String::from(invite().secret)));
    }

    #[test]
    fn joining_needs_the_private_key() {
        let join = Join::new(&invite(), &secret(2)).unwrap();
        assert!(join.is_proven(&secret(1), URL));

        let mut stolen = join.clone();
        stolen.key = secret(3).public();
        assert!(!stolen.is_proven(&secret(1), URL), "someone else's key");
        let mut weak = join.clone();
        weak.key = [0; 32].into();
        assert!(!weak.is_proven(&secret(1), URL));
    }

    #[test]
    fn a_proof_is_only_good_for_one_invite_and_hub() {
        let join = Join::new(&invite(), &secret(2)).unwrap();
        assert!(!join.is_proven(&secret(4), URL));
        assert!(!join.is_proven(&secret(1), "https://other.example.com"));
        let mut other = join.clone();
        other.secret = Hidden([8; 16]);
        assert!(!other.is_proven(&secret(1), URL));

        let mut fake = invite();
        fake.hub = [0; 32].into();
        assert!(Join::new(&fake, &secret(2)).is_none());
    }

    #[test]
    fn a_join_survives_json() {
        let join = Join::new(&invite(), &secret(2)).unwrap();
        let json = serde_json::to_string(&join).unwrap();
        let read: Join = serde_json::from_str(&json).unwrap();
        assert!(read.is_proven(&secret(1), URL));
        for bad in ["\"abc\"", "\"not base64!\""] {
            assert!(serde_json::from_str::<InviteSecret>(bad).is_err());
        }
    }

    #[test]
    fn members_are_recognized_by_their_header() {
        let hub = secret(1);
        let header = authorization(&secret(2), &hub.public()).unwrap();
        assert_eq!(authenticate(&header, &hub), Some(secret(2).public()));
        assert_eq!(authenticate(&header, &secret(5)), None, "another hub");

        // The token of one member with the key of another
        let (_, token) = header.split_once('.').unwrap();
        let mixed = format!("Bearer {}.{token}", secret(3).public().to_url());
        assert_eq!(authenticate(&mixed, &hub), None);
        for bad in ["", "Basic abc", "Bearer abc", "Bearer a.b", &header[..60]] {
            assert_eq!(authenticate(bad, &hub), None, "{bad}");
        }
        assert_eq!(authorization(&secret(2), &[0; 32].into()), None);
    }

    #[test]
    fn a_token_is_no_proof() {
        // Both come from the same shared value
        let join = Join::new(&invite(), &secret(2)).unwrap();
        let token = token(&secret(2), &secret(1).public()).unwrap();
        assert_ne!(join.proof, token);
    }
}
