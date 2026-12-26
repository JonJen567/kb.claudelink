//! Invite codes and end-to-end encryption.

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::Aes256Gcm;
use anyhow::{Context, Result};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use sha2::Sha256;

const PREFIX: &str = "clink1-";
const VERSION: u8 = 1;
const NONCE_BYTES: usize = 12;

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system random source must work");
    bytes
}

pub fn random_hex<const N: usize>() -> String {
    hex(&random::<N>())
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn from_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.is_ascii() {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..N).map(|i| u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()).collect();
    bytes?.try_into().ok()
}

pub fn new_invite() -> String {
    format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(random::<32>()))
}

/// What an invite code unlocks. The relay only sees the topic, and the key
/// cannot be worked out from it.
pub struct Keys {
    pub topic: String,
    cipher: Aes256Gcm,
}

impl Keys {
    pub fn from_invite(code: &str) -> Result<Self> {
        let secret = code
            .trim()
            .strip_prefix(PREFIX)
            .and_then(|body| URL_SAFE_NO_PAD.decode(body).ok())
            .filter(|secret| secret.len() == 32)
            .context("That invite code is not complete. Copy the whole code and try again.")?;
        let hkdf = Hkdf::<Sha256>::new(None, &secret);
        let mut topic = [0; 20];
        let mut key = [0; 32];
        hkdf.expand(b"claude-link/topic", &mut topic).expect("valid length");
        hkdf.expand(b"claude-link/key", &mut key).expect("valid length");
        Ok(Self {
            topic: format!("cl{}", hex(&topic)),
            cipher: Aes256Gcm::new_from_slice(&key).expect("valid length"),
        })
    }

    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        let nonce = random::<NONCE_BYTES>();
        let payload = Payload { msg: plain, aad: self.topic.as_bytes() };
        let body = self.cipher.encrypt((&nonce).into(), payload).expect("message fits in memory");
        [&[VERSION], &nonce[..], &body].concat()
    }

    /// Returns nothing for data that was not sealed with this invite code.
    pub fn open(&self, sealed: &[u8]) -> Option<Vec<u8>> {
        let (&version, rest) = sealed.split_first()?;
        let (nonce, body) = rest.split_first_chunk::<NONCE_BYTES>()?;
        if version != VERSION {
            return None;
        }
        let payload = Payload { msg: body, aad: self.topic.as_bytes() };
        self.cipher.decrypt(nonce.into(), payload).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_only_with_the_same_invite() {
        let invite = new_invite();
        let sealed = Keys::from_invite(&invite).unwrap().seal("hei på deg".as_bytes());
        let friend = Keys::from_invite(&format!(" {invite}\n")).unwrap();
        assert_eq!(friend.open(&sealed).unwrap(), "hei på deg".as_bytes());

        let stranger = Keys::from_invite(&new_invite()).unwrap();
        assert!(stranger.open(&sealed).is_none());
    }

    #[test]
    fn rejects_changed_or_short_data() {
        let keys = Keys::from_invite(&new_invite()).unwrap();
        let mut sealed = keys.seal(b"hello");
        *sealed.last_mut().unwrap() ^= 1;
        assert!(keys.open(&sealed).is_none());
        assert!(keys.open(&[]).is_none());
        assert!(keys.open(&[1, 2, 3]).is_none());
    }

    #[test]
    fn rejects_incomplete_invites() {
        let invite = new_invite();
        assert!(Keys::from_invite(&invite[..invite.len() - 4]).is_err());
        assert!(Keys::from_invite("hello").is_err());
    }
}
