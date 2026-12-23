//! Finds, downloads, checks and installs new releases.

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub mod install;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;

use anyhow::{Context, Result, bail, ensure};
use ed25519_dalek::Signature;
pub use ed25519_dalek::VerifyingKey;
pub use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
    time::Duration,
};
use ureq::Agent;

const MANIFEST_TIMEOUT: Duration = Duration::from_secs(60);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(60 * 60);
const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// What a channel offers, as published in its `manifest-<channel>.json`.
/// Unknown fields are ignored, so that later releases can add some.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Package {
    pub url: String,
    /// In lowercase hex.
    pub sha256: String,
    pub size: u64,
}

/// Reads a public key from its 64 hex digits.
pub fn parse_key(hex: &str) -> Result<VerifyingKey> {
    VerifyingKey::from_bytes(&parse_hex(hex)?).context("malformed update key")
}

/// Reads the bytes of a public or secret key.
pub fn parse_hex(hex: &str) -> Result<[u8; 32]> {
    let is_hex = hex.len() == 64 && hex.bytes().all(|digit| digit.is_ascii_hexdigit());
    ensure!(is_hex, "the update key must have 64 hex digits");
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..][..2], 16)?;
    }
    Ok(bytes)
}

/// The key of this computer's package in `Manifest::packages`.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Servers learn the version and the platform from this, and nothing else about the user.
fn agent(timeout: Duration) -> Agent {
    let config = Agent::config_builder()
        .user_agent(format!(
            "null-term/{} ({})",
            env!("CARGO_PKG_VERSION"),
            platform()
        ))
        .timeout_connect(Some(MANIFEST_TIMEOUT))
        .timeout_global(Some(timeout));
    config.build().into()
}

impl Manifest {
    /// Gets the manifest at `url`, whose signature is next to it in a `.sig` file.
    pub fn fetch(url: &str, key: &VerifyingKey) -> Result<Self> {
        let agent = agent(MANIFEST_TIMEOUT);
        let get = |url: &str| -> Result<Vec<u8>> {
            let mut response = agent
                .get(url)
                .call()
                .with_context(|| format!("could not get {url}"))?;
            let body = response.body_mut().with_config().limit(MAX_MANIFEST_BYTES);
            body.read_to_vec()
                .with_context(|| format!("could not read {url}"))
        };
        Self::verify(&get(url)?, &get(&format!("{url}.sig"))?, key)
    }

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
    /// Puts the package at `file`, which exists afterwards only if it is the right one.
    pub fn download(&self, file: &Path) -> Result<()> {
        // Left by an earlier run.
        if let Ok(existing) = File::open(file)
            && self.copy(existing, io::sink()).is_ok()
        {
            return Ok(());
        }
        let response = agent(DOWNLOAD_TIMEOUT)
            .get(&self.url)
            .call()
            .with_context(|| format!("could not get {}", self.url))?;
        let mut part = file.as_os_str().to_owned();
        part.push(".part");
        let part = Path::new(&part);
        let result = File::create(part)
            .context("could not create the download")
            .and_then(|mut to| {
                self.copy(response.into_body().into_reader(), &mut to)?;
                to.sync_all().context("could not write the download")
            })
            .and_then(|()| fs::rename(part, file).context("could not keep the download"));
        if result.is_err() {
            let _ = fs::remove_file(part);
        }
        result
    }

    /// Fails unless `download` is exactly the file that the manifest describes.
    fn copy(&self, download: impl Read, mut to: impl Write) -> Result<()> {
        // One byte more than expected is enough to tell that it is too long.
        let mut download = download.take(self.size.saturating_add(1));
        let mut hasher = Sha256::new();
        let mut buffer = vec![0; 64 * 1024];
        let mut size = 0;
        loop {
            let read = match download.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error).context("could not read the download"),
            };
            hasher.update(&buffer[..read]);
            to.write_all(&buffer[..read])
                .context("could not write the download")?;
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
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        thread,
    };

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
    fn a_key_is_read_from_hex() {
        let key = SigningKey::from_bytes(&[1; 32]).verifying_key();
        let hex: String = key.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(parse_key(&hex).unwrap(), key);
        assert!(parse_key(&hex[1..]).is_err());
        assert!(parse_key(&"g".repeat(64)).is_err());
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
        let accepts = |download: &[u8]| package.copy(download, io::sink()).is_ok();
        assert!(accepts(b"abc"));
        assert!(!accepts(b"abd"));
        assert!(!accepts(b"ab"));
        assert!(!accepts(b"abcd"));
    }

    /// Answers one request for each of `files`, and returns the address.
    fn serve(files: Vec<(&'static str, Vec<u8>)>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || {
            for _ in 0..files.len() {
                let (mut stream, _) = listener.accept().unwrap();
                let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
                let request = lines.next().unwrap().unwrap();
                while !lines.next().unwrap().unwrap().is_empty() {}
                let path = request.split(' ').nth(1).unwrap();
                let found = files.iter().find(|(name, _)| *name == path);
                let (status, body) = match found {
                    Some((_, body)) => ("200 OK", &body[..]),
                    None => ("404 Not Found", &b""[..]),
                };
                let length = body.len();
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                )
                .unwrap();
                stream.write_all(body).unwrap();
            }
        });
        address
    }

    #[test]
    fn a_manifest_is_fetched_with_its_signature() {
        let signer = SigningKey::from_bytes(&[1; 32]);
        let signature = signer.sign(JSON.as_bytes()).to_bytes().to_vec();
        let address = serve(vec![
            ("/manifest.json", JSON.into()),
            ("/manifest.json.sig", signature),
        ]);
        let url = format!("{address}/manifest.json");
        let fetched = Manifest::fetch(&url, &signer.verifying_key());
        assert_eq!(fetched.unwrap(), manifest());

        let address = serve(vec![("/other", Vec::new())]);
        let url = format!("{address}/manifest.json");
        assert!(Manifest::fetch(&url, &signer.verifying_key()).is_err());
    }

    #[test]
    fn only_a_right_download_is_kept() {
        let dir = std::env::temp_dir().join(format!("null-term-updater-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("package");
        let mut package = manifest().packages["macos-aarch64"].clone();

        package.url = serve(vec![("/", b"abd".to_vec())]);
        assert!(package.download(&file).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);

        // Also replaces a wrong file that is already there.
        fs::write(&file, "old").unwrap();
        package.url = serve(vec![("/", b"abc".to_vec())]);
        package.download(&file).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"abc");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        // The server is gone by now, so this uses the file.
        package.download(&file).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
