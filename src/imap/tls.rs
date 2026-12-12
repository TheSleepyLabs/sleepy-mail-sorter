//! TLS for Bridge. Bridge uses its own self-signed certificate, so normal certificate
//! checks can't work. Instead: trust on first use. We show the certificate's owner and
//! SHA-256 fingerprint once, save the fingerprint, and from then on refuse any other
//! certificate (so nothing else on the computer can pretend to be Bridge).

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, Error as TlsError, SignatureScheme};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex};

/// The one TLS crypto provider (pure-Rust-friendly *ring*; aws-lc-rs would need cmake and
/// a C toolchain on every platform). rustls 0.23.48 marked it deprecated only because ring
/// has no post-quantum key exchange; classic X25519/P-256 is still secure, and the only TLS
/// we do is to Bridge on this computer plus downloads whose signature/hash is checked anyway.
#[allow(deprecated)]
pub fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

pub fn sha256_hex(der: &[u8]) -> String {
    hex::encode(Sha256::digest(der))
}

/// What the verifier does with the certificate it is shown.
#[derive(Debug)]
enum Mode {
    /// Only accept this SHA-256 (hex).
    Pin(String),
    /// Accept anything, but remember it (first contact, before the user says yes).
    Capture(Mutex<Option<Vec<u8>>>),
}

#[derive(Debug)]
pub struct BridgeVerifier {
    mode: Mode,
    provider: Arc<CryptoProvider>,
}

impl BridgeVerifier {
    pub fn pinned(fingerprint_hex: &str) -> Arc<Self> {
        Arc::new(Self {
            mode: Mode::Pin(fingerprint_hex.to_ascii_lowercase()),
            provider: provider(),
        })
    }

    pub fn capture() -> Arc<Self> {
        Arc::new(Self {
            mode: Mode::Capture(Mutex::new(None)),
            provider: provider(),
        })
    }

    /// The certificate seen by a capturing verifier.
    pub fn captured(&self) -> Option<Vec<u8>> {
        match &self.mode {
            Mode::Capture(m) => m.lock().ok().and_then(|g| g.clone()),
            Mode::Pin(_) => None,
        }
    }
}

impl ServerCertVerifier for BridgeVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, TlsError> {
        match &self.mode {
            Mode::Pin(want) => {
                if &sha256_hex(end_entity.as_ref()) == want {
                    Ok(ServerCertVerified::assertion())
                } else {
                    Err(TlsError::General(CERT_CHANGED.into()))
                }
            }
            Mode::Capture(slot) => {
                if let Ok(mut g) = slot.lock() {
                    *g = Some(end_entity.as_ref().to_vec());
                }
                Ok(ServerCertVerified::assertion())
            }
        }
    }

    // The handshake signature is still checked for real: it proves the server holds the
    // private key of the certificate we pinned.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, TlsError> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

pub const CERT_CHANGED: &str = "Bridge's certificate has changed";

pub fn client_config(verifier: Arc<BridgeVerifier>) -> anyhow::Result<Arc<ClientConfig>> {
    let cfg = ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// The parts of a certificate worth showing to a person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertInfo {
    pub sha256: String,
    pub organization: String,
    pub common_name: String,
    pub not_after: String,
}

pub fn describe_cert(der: &[u8]) -> CertInfo {
    let sha256 = sha256_hex(der);
    match x509_parser::parse_x509_certificate(der) {
        Ok((_, cert)) => {
            let subject = cert.subject();
            let first =
                |it: &mut dyn Iterator<Item = &x509_parser::x509::AttributeTypeAndValue>| {
                    it.next()
                        .and_then(|a| a.as_str().ok())
                        .unwrap_or("")
                        .to_string()
                };
            CertInfo {
                sha256,
                organization: first(&mut subject.iter_organization()),
                common_name: first(&mut subject.iter_common_name()),
                not_after: cert.validity().not_after.to_string(),
            }
        }
        Err(_) => CertInfo {
            sha256,
            organization: String::new(),
            common_name: String::new(),
            not_after: String::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_accepts_only_the_saved_fingerprint() {
        let der = CertificateDer::from(vec![1u8, 2, 3]);
        let good = BridgeVerifier::pinned(&sha256_hex(&[1, 2, 3]));
        let name = ServerName::try_from("127.0.0.1").unwrap();
        assert!(
            good.verify_server_cert(&der, &[], &name, &[], UnixTime::now())
                .is_ok()
        );
        let bad = BridgeVerifier::pinned(&sha256_hex(&[9]));
        let err = bad
            .verify_server_cert(&der, &[], &name, &[], UnixTime::now())
            .unwrap_err();
        assert!(err.to_string().contains(CERT_CHANGED));
    }

    #[test]
    fn capture_remembers_the_certificate() {
        let v = BridgeVerifier::capture();
        let name = ServerName::try_from("127.0.0.1").unwrap();
        v.verify_server_cert(
            &CertificateDer::from(vec![7u8; 4]),
            &[],
            &name,
            &[],
            UnixTime::now(),
        )
        .unwrap();
        assert_eq!(v.captured(), Some(vec![7u8; 4]));
    }

    #[test]
    fn garbage_cert_still_has_a_fingerprint() {
        let info = describe_cert(b"not a cert");
        assert_eq!(info.sha256.len(), 64);
        assert!(info.organization.is_empty());
    }
}
