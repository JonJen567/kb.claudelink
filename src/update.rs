//! Signed updates. A new version installs only when it was signed with the
//! private key that belongs to `update-key.pub`.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::crypto::{from_hex, hex};

pub const MANIFEST: &str = "latest.json";
const PUBLIC_KEY: &str = include_str!("../update-key.pub");
const MAX_SIZE: usize = 100_000_000;

/// Describes the newest release. It is published next to the program files.
#[derive(Serialize, Deserialize)]
pub struct Manifest {
    pub version: String,
    /// One program per platform, such as `windows-x86_64`.
    pub programs: BTreeMap<String, Program>,
}

#[derive(Serialize, Deserialize)]
pub struct Program {
    pub file: String,
    pub signature: String,
}

pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The signature covers the version and platform too, so an old or foreign
/// build cannot be passed off as a new one.
fn signed_text(version: &str, platform: &str, program: &[u8]) -> Vec<u8> {
    format!("claude-link update\n{version}\n{platform}\n{}", hex(&Sha256::digest(program))).into_bytes()
}

pub fn sign(key: &SigningKey, version: &str, platform: &str, program: &[u8]) -> String {
    hex(&key.sign(&signed_text(version, platform, program)).to_bytes())
}

fn numbers(version: &str) -> Option<[u32; 3]> {
    let parts: Option<Vec<u32>> = version.split('.').map(|part| part.parse().ok()).collect();
    parts?.try_into().ok()
}

pub struct Updater {
    http: Client,
    base: Url,
    key: VerifyingKey,
    current: String,
}

pub struct Update {
    pub version: String,
    program: Vec<u8>,
}

impl Updater {
    /// Returns nothing while no place to publish updates is set in Cargo.toml.
    pub fn for_this_app() -> Result<Option<Self>> {
        let base = match std::env::var("CLAUDE_LINK_UPDATES") {
            Ok(base) => base,
            Err(_) if env!("CARGO_PKG_REPOSITORY").is_empty() => return Ok(None),
            Err(_) => concat!(env!("CARGO_PKG_REPOSITORY"), "/releases/latest/download/").to_owned(),
        };
        let key = from_hex(PUBLIC_KEY.trim()).context("update-key.pub is not a valid key")?;
        Self::new(&base, VerifyingKey::from_bytes(&key)?, env!("CARGO_PKG_VERSION")).map(Some)
    }

    pub fn new(base: &str, key: VerifyingKey, current: &str) -> Result<Self> {
        let http = Client::builder().connect_timeout(Duration::from_secs(15)).timeout(Duration::from_secs(600)).build()?;
        Ok(Self { http, base: Url::parse(base)?, key, current: current.into() })
    }

    /// Downloads and verifies a newer version, if there is one.
    pub async fn find(&self) -> Result<Option<Update>> {
        let manifest: Manifest = serde_json::from_slice(&self.get(MANIFEST).await?)?;
        let newest = numbers(&manifest.version).context("The update has an odd version number")?;
        if Some(newest) <= numbers(&self.current) {
            return Ok(None);
        }
        let platform = platform();
        let Some(listed) = manifest.programs.get(&platform) else { return Ok(None) };
        let program = self.get(&listed.file).await?;
        let signature = Signature::from_bytes(&from_hex(&listed.signature).context("The update has no valid signature")?);
        self.key
            .verify_strict(&signed_text(&manifest.version, &platform, &program), &signature)
            .context("The update was not signed with the right key")?;
        Ok(Some(Update { version: manifest.version, program }))
    }

    async fn get(&self, file: &str) -> Result<Vec<u8>> {
        let mut response = self.http.get(self.base.join(file)?).send().await?.error_for_status()?;
        let mut data = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            data.extend_from_slice(&chunk);
            ensure!(data.len() <= MAX_SIZE, "The update is too large");
        }
        Ok(data)
    }
}

impl Update {
    /// Swaps the program file. The new version runs from the next start.
    pub fn install(&self) -> Result<()> {
        let path = std::env::temp_dir().join(format!("claude-link-{}", crate::crypto::random_hex::<8>()));
        let mut file = std::fs::File::create_new(&path)?;
        file.write_all(&self.program)?;
        drop(file);
        let swapped = self_replace::self_replace(&path);
        let _ = std::fs::remove_file(&path);
        Ok(swapped?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;

    async fn publish(version: &str, signature: String, program: &'static [u8]) -> String {
        let listed = Program { file: "app.exe".into(), signature };
        let manifest = Manifest { version: version.into(), programs: BTreeMap::from([(platform(), listed)]) };
        let manifest = serde_json::to_string(&manifest).unwrap();
        let routes = Router::new()
            .route("/latest.json", get(|| async { manifest }))
            .route("/app.exe", get(move || async move { program }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async { axum::serve(listener, routes).await });
        base
    }

    async fn find(base: &str, key: &SigningKey) -> Result<Option<Update>> {
        Updater::new(base, key.verifying_key(), "1.9.0").unwrap().find().await
    }

    #[tokio::test]
    async fn accepts_only_newer_versions_signed_with_the_right_key() {
        let key = SigningKey::from_bytes(&[7; 32]);
        let stranger = SigningKey::from_bytes(&[8; 32]);
        let sign = |key, version| sign(key, version, &platform(), b"new program");

        let base = publish("1.10.0", sign(&key, "1.10.0"), b"new program").await;
        let update = find(&base, &key).await.unwrap().unwrap();
        assert_eq!((update.version.as_str(), update.program.as_slice()), ("1.10.0", &b"new program"[..]));

        let base = publish("1.10.0", sign(&key, "1.10.0"), b"evil program").await;
        assert!(find(&base, &key).await.is_err(), "changed program");
        let base = publish("1.10.0", sign(&stranger, "1.10.0"), b"new program").await;
        assert!(find(&base, &key).await.is_err(), "wrong key");
        let base = publish("1.10.0", sign(&key, "1.2.0"), b"new program").await;
        assert!(find(&base, &key).await.is_err(), "old build under a new number");
        for version in ["1.9.0", "1.2.0"] {
            let base = publish(version, sign(&key, version), b"new program").await;
            assert!(find(&base, &key).await.unwrap().is_none(), "{version}");
        }
    }
}
