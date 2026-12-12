//! Checking Proton's signature on the Bridge package, in pure Rust (rPGP), against
//! Proton's public key that is built into this program.
//!
//! The key is checked against its published fingerprint every time it's used, so a
//! swapped `assets/bridge_pubkey.gpg` can't slip through unnoticed.

use anyhow::{Context, Result, anyhow, bail};
use pgp::composed::{Deserializable, DetachedSignature, SignedPublicKey};
use pgp::types::KeyDetails;
use std::io::{BufReader, Read};
use std::path::Path;

/// Proton Mail Bridge signing key, from https://proton.me/download/bridge/bridge_pubkey.gpg
pub const BRIDGE_KEY: &[u8] = include_bytes!("../assets/bridge_pubkey.gpg");
pub const BRIDGE_FINGERPRINT: &str = "D51E64D3E63EDC3EEF7864CEE2C75D68E6234B07";

/// Parse a public key (binary or ASCII-armoured) and require an exact fingerprint.
pub fn load_key(bytes: &[u8], expected_fpr: &str) -> Result<SignedPublicKey> {
    let key = if bytes.starts_with(b"-----BEGIN") {
        SignedPublicKey::from_armor_single(bytes)
            .map(|(k, _)| k)
            .context("could not read the armoured public key")?
    } else {
        SignedPublicKey::from_bytes(bytes).context("could not read the public key")?
    };
    let fpr = format!("{:X}", key.fingerprint());
    if !fpr.eq_ignore_ascii_case(expected_fpr) {
        bail!("the built-in signing key has the wrong fingerprint ({fpr}); refusing to trust it");
    }
    let own = self_signed_only(&key);
    if own.details.users.is_empty() {
        bail!("the signing key has no self-signed user ID; refusing to trust it");
    }
    own.verify_bindings()
        .context("the signing key's own self-signatures don't check out")?;
    if own
        .details
        .revocation_signatures
        .iter()
        .any(|r| r.verify_key(&own.primary_key).is_ok())
    {
        bail!("the signing key has been revoked by its owner; refusing to trust it");
    }
    Ok(own)
}

/// Keep only the key's own signatures. Proton's key also carries certifications from
/// other people's keys (web of trust), which we can't check (we don't have those keys)
/// and don't need: trust comes from the pinned fingerprint.
fn self_signed_only(key: &SignedPublicKey) -> SignedPublicKey {
    let id = key.legacy_key_id();
    let fpr = key.fingerprint();
    let is_self = |s: &pgp::packet::Signature| {
        s.issuer_fingerprint().iter().any(|f| **f == fpr)
            || s.issuer_key_id().iter().any(|k| **k == id)
    };
    let mut k = key.clone();
    for u in &mut k.details.users {
        u.signatures.retain(is_self);
    }
    k.details.users.retain(|u| !u.signatures.is_empty());
    for a in &mut k.details.user_attributes {
        a.signatures.retain(is_self);
    }
    k.details
        .user_attributes
        .retain(|a| !a.signatures.is_empty());
    k.details.revocation_signatures.retain(is_self);
    k
}

pub fn bridge_key() -> Result<SignedPublicKey> {
    load_key(BRIDGE_KEY, BRIDGE_FINGERPRINT)
}

fn read_signature(sig: &[u8]) -> Result<DetachedSignature> {
    if sig.starts_with(b"-----BEGIN") {
        Ok(DetachedSignature::from_armor_single(sig)
            .map(|(s, _)| s)
            .context("could not read the signature file")?)
    } else {
        DetachedSignature::from_bytes(sig).context("could not read the signature file")
    }
}

/// Verify a detached signature over `data` (streamed, so an 85 MB package is fine).
pub fn verify_with_key<R: Read>(key: &SignedPublicKey, sig: &[u8], data: R) -> Result<()> {
    let sig = read_signature(sig)?;
    sig.signature
        .verify(key, data)
        .map_err(|e| anyhow!("signature check FAILED: {e}"))
}

/// Verify a downloaded Bridge package with Proton's built-in key.
pub fn verify_bridge_file(file: &Path, sig: &[u8]) -> Result<()> {
    let key = bridge_key()?;
    let f = std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
    verify_with_key(&key, sig, BufReader::with_capacity(1 << 20, f))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Vec<u8> {
        let p = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/signature")
            .join(name);
        std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    const TEST_FPR: &str = "133EE41F989A4DF5895A8794F04E00690EFB625D";

    #[test]
    fn built_in_key_is_protons() {
        let key = bridge_key().expect("embedded key must load");
        assert_eq!(format!("{:X}", key.fingerprint()), BRIDGE_FINGERPRINT);
        // Wrong expected fingerprint = refused.
        assert!(load_key(BRIDGE_KEY, TEST_FPR).is_err());
    }

    #[test]
    fn good_signature_passes() {
        let key = load_key(&fixture("test_pubkey.gpg"), TEST_FPR).unwrap();
        verify_with_key(&key, &fixture("data.txt.sig"), &fixture("data.txt")[..]).unwrap();
    }

    #[test]
    fn one_changed_byte_fails() {
        let key = load_key(&fixture("test_pubkey.gpg"), TEST_FPR).unwrap();
        let mut data = fixture("data.txt");
        data[10] ^= 0x01;
        assert!(verify_with_key(&key, &fixture("data.txt.sig"), &data[..]).is_err());
        let mut longer = fixture("data.txt");
        longer.push(b'\n');
        assert!(verify_with_key(&key, &fixture("data.txt.sig"), &longer[..]).is_err());
    }

    #[test]
    fn wrong_key_or_garbage_signature_fails() {
        // Proton's key must not accept a signature made by the test key.
        let bridge = bridge_key().unwrap();
        assert!(
            verify_with_key(&bridge, &fixture("data.txt.sig"), &fixture("data.txt")[..]).is_err()
        );
        // Proton's real package signature over the wrong data must fail.
        let real_sig = fixture("protonmail-bridge-3.27.2-1.x86_64.rpm.sig");
        assert!(verify_with_key(&bridge, &real_sig, &b"not the package"[..]).is_err());
        assert!(verify_with_key(&bridge, b"garbage", &b"x"[..]).is_err());
    }

    /// Verifies Proton's real signature on the real 85 MB Bridge RPM. Ignored by default
    /// because the RPM isn't in the repository; run with
    /// `SMS_BRIDGE_RPM=/path/to/protonmail-bridge-3.27.2-1.x86_64.rpm cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn real_bridge_rpm_signature() {
        let rpm = std::env::var("SMS_BRIDGE_RPM").expect("set SMS_BRIDGE_RPM");
        let sig = fixture("protonmail-bridge-3.27.2-1.x86_64.rpm.sig");
        verify_bridge_file(Path::new(&rpm), &sig).expect("real package must verify");

        // The same file with one byte flipped in the middle must fail.
        struct Flip<R> {
            inner: R,
            pos: u64,
            at: u64,
        }
        impl<R: Read> Read for Flip<R> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.inner.read(buf)?;
                let start = self.pos;
                self.pos += n as u64;
                if (start..self.pos).contains(&self.at) {
                    buf[(self.at - start) as usize] ^= 0x01;
                }
                Ok(n)
            }
        }
        let f = std::fs::File::open(&rpm).unwrap();
        let len = f.metadata().unwrap().len();
        let flipped = Flip {
            inner: BufReader::new(f),
            pos: 0,
            at: len / 2,
        };
        assert!(verify_with_key(&bridge_key().unwrap(), &sig, flipped).is_err());
    }
}
