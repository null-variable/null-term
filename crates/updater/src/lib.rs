//! Decides which release to update to, and whether what was downloaded is that release.

use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::{Signature, VerifyingKey};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io::Read};

/// What a channel offers, as published in its `manifest-<channel>.json`.
/// Unknown fields are ignored, so that later releases can add some.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Manifest {
    pub version: Version,
    pub release_date: String,
    pub notes: String,
    /// By platform, such as `macos-aarch64`. See `platform`.
    pub packages: BTreeMap<String, Package>,
    /// The mux protocols that the release can speak.
    pub mux_protocol: u16,
    pub min_mux_protocol: u16,
    /// Older versions have to be installed anew.
    pub min_updatable_from: Version,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Package {
    pub url: String,
    /// In lowercase hex.
    pub sha256: String,
    pub size: u64,
}

/// The key of this computer's package in `Manifest::packages`.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

impl Manifest {
    /// Reads nothing from `json` before its signature turns out to be right.
    pub fn verify(json: &[u8], signature: &[u8], key: &VerifyingKey) -> Result<Self> {
        let signature = Signature::from_slice(signature).context("malformed signature")?;
        key.verify_strict(json, &signature)
            .context("the update manifest is not signed by null-term")?;
        serde_json::from_slice(json).context("malformed update manifest")
    }

    /// The package to update `current` with, or `None` when the release is not newer.
    pub fn update_for(&self, current: &Version, platform: &str) -> Result<Option<&Package>> {
        // Also keeps an old manifest, whose signature stays valid, from bringing back old bugs.
        if self.version.cmp_precedence(current).is_le() {
            return Ok(None);
        }
        if current.cmp_precedence(&self.min_updatable_from).is_lt() {
            bail!(
                "{current} is too old to update to {}; install it anew",
                self.version
            );
        }
        let package = self.packages.get(platform);
        package
            .with_context(|| format!("{} has no package for {platform}", self.version))
            .map(Some)
    }
}

impl Package {
    /// Fails unless `download` is exactly the file that the manifest describes.
    pub fn verify(&self, download: impl Read) -> Result<()> {
        // One byte more than expected is enough to tell that it is too long.
        let mut download = download.take(self.size.saturating_add(1));
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut size = 0;
        loop {
            let read = match download.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("could not read the download"),
            };
            hasher.update(&buffer[..read]);
            size += read as u64;
        }
        ensure!(size == self.size, "the download has the wrong size");
        let hash: String = hasher
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        ensure!(hash == self.sha256, "the download has the wrong hash");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    const JSON: &str = r#"{
        "version": "0.5.0",
        "release_date": "2026-08-12",
        "notes": "Faster.",
        "packages": {
            "macos-aarch64": {
                "url": "https://example.com/null-term.dmg",
                "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
                "size": 3
            }
        },
        "mux_protocol": 26,
        "min_mux_protocol": 25,
        "min_updatable_from": "0.3.0",
        "added_later": true
    }"#;

    fn manifest() -> Manifest {
        serde_json::from_str(JSON).unwrap()
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn only_a_manifest_signed_with_the_key_is_read() {
        let signer = SigningKey::from_bytes(&[1; 32]);
        let key = signer.verifying_key();
        let signature = signer.sign(JSON.as_bytes()).to_bytes();
        let read = Manifest::verify(JSON.as_bytes(), &signature, &key);
        assert_eq!(read.unwrap(), manifest());

        let changed = JSON.replace("0.5.0", "0.6.0");
        assert!(Manifest::verify(changed.as_bytes(), &signature, &key).is_err());
        let other = SigningKey::from_bytes(&[2; 32]).sign(JSON.as_bytes());
        assert!(Manifest::verify(JSON.as_bytes(), &other.to_bytes(), &key).is_err());
        assert!(Manifest::verify(JSON.as_bytes(), &signature[..63], &key).is_err());
    }

    #[test]
    fn only_newer_releases_are_offered() {
        let manifest = manifest();
        let offered = |current: &str| {
            let update = manifest.update_for(&version(current), "macos-aarch64");
            update.unwrap().is_some()
        };
        assert!(offered("0.3.0"));
        assert!(offered("0.4.9"));
        assert!(offered("0.5.0-nightly.1"));
        assert!(!offered("0.5.0"));
        assert!(!offered("0.5.0+build"));
        assert!(!offered("0.6.0-nightly.1"));
        assert!(!offered("1.0.0"));
    }

    #[test]
    fn a_release_that_cannot_be_installed_is_an_error() {
        let manifest = manifest();
        assert!(
            manifest
                .update_for(&version("0.2.9"), "macos-aarch64")
                .is_err()
        );
        assert!(
            manifest
                .update_for(&version("0.4.0"), "plan9-mips")
                .is_err()
        );
    }

    #[test]
    fn only_the_described_file_is_accepted() {
        let package = &manifest().packages["macos-aarch64"];
        assert!(package.verify(&b"abc"[..]).is_ok());
        assert!(package.verify(&b"abd"[..]).is_err());
        assert!(package.verify(&b"ab"[..]).is_err());
        assert!(package.verify(&b"abcd"[..]).is_err());
    }
}
