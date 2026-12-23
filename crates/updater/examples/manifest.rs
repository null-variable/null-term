//! Writes the signed update manifest of a release.
//!
//! `NULL_TERM_SIGNING_KEY` has the secret key as 64 hex digits, such as from `openssl rand -hex 32`.
//! `manifest key` prints the public key, which releases are built with as `NULL_TERM_UPDATE_KEY`.

use anyhow::{Context, Result, bail};
use ed25519_dalek::{Signer, SigningKey};
use mux_protocol::{MIN_PROTOCOL, PROTOCOL};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, path::Path};
use updater::{Manifest, Package, Version};

/// Raise this when older versions can no longer update themselves.
const MIN_UPDATABLE_FROM: Version = Version::new(0, 1, 0);

fn main() -> Result<()> {
    let secret = std::env::var("NULL_TERM_SIGNING_KEY").context("set NULL_TERM_SIGNING_KEY")?;
    let signer = SigningKey::from_bytes(&updater::parse_hex(&secret)?);
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["key"] => {
            println!("{}", hex(signer.verifying_key().as_bytes()));
            Ok(())
        }
        ["sign", output, date, notes, url, ref packages @ ..] if !packages.is_empty() => {
            sign(&signer, Path::new(output), date, notes, url, packages)
        }
        _ => bail!(
            "usage: manifest key | manifest sign <output> <date> <notes file> <download url> <platform>=<file>..."
        ),
    }
}

fn sign(
    signer: &SigningKey,
    output: &Path,
    date: &str,
    notes: &str,
    url: &str,
    files: &[&str],
) -> Result<()> {
    let mut packages = BTreeMap::new();
    for entry in files {
        let (platform, file) = entry
            .split_once('=')
            .with_context(|| format!("{entry} is not <platform>=<file>"))?;
        let content = fs::read(file).with_context(|| format!("could not read {file}"))?;
        let name = Path::new(file).file_name().and_then(|name| name.to_str());
        let package = Package {
            url: format!("{url}/{}", name.context("a package has no usable name")?),
            sha256: hex(&Sha256::digest(&content)),
            size: content.len() as u64,
        };
        if packages.insert(platform.to_owned(), package).is_some() {
            bail!("{platform} has more than one package");
        }
    }
    let manifest = Manifest {
        version: Version::parse(env!("CARGO_PKG_VERSION"))?,
        release_date: date.into(),
        notes: fs::read_to_string(notes)
            .with_context(|| format!("could not read {notes}"))?
            .trim()
            .into(),
        packages,
        mux_protocol: PROTOCOL,
        min_mux_protocol: MIN_PROTOCOL,
        min_updatable_from: MIN_UPDATABLE_FROM,
    };
    let json = serde_json::to_vec_pretty(&manifest)?;
    let signature = signer.sign(&json).to_bytes();
    // What the app does with it.
    Manifest::verify(&json, &signature, &signer.verifying_key())?;
    fs::write(output, &json).context("could not write the manifest")?;
    let mut signature_file = output.as_os_str().to_owned();
    signature_file.push(".sig");
    fs::write(signature_file, signature).context("could not write the signature")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}
