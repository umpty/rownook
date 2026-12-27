//! Encryption, and who the server turns out to be.

use crate::session::{Problem, Protection, Result};
use crate::value::hex;
use crate::wire::target::Road;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, aws_lc_rs};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use sha2::{Digest, Sha256};
use std::sync::{Arc, Mutex, PoisonError};
use tokio_rustls::TlsConnector;

/// What is asked of the encryption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Without a certificate that is trusted there is no connection.
    Trusted,
    /// Encrypt when the server offers it. Only for roads that are safe without it.
    Offered,
    Off,
}

#[derive(Clone, Debug)]
pub struct Encryption {
    pub mode: Mode,
    /// Certificates in PEM that may sign the one of the server, in place of those of the system.
    pub authorities: Option<Vec<u8>>,
    /// The SHA-256 of a certificate that was trusted by hand.
    pub pinned: Option<String>,
}

#[derive(Debug)]
struct Judge {
    provider: Arc<CryptoProvider>,
    known: Arc<dyn ServerCertVerifier>,
    pinned: Option<String>,
    lenient: bool,
    found: Mutex<Option<Finding>>,
}

#[derive(Clone, Debug)]
enum Finding {
    Verified,
    Pinned,
    Unverified,
    Unknown { fingerprint: String, reason: String },
}

/// The SHA-256 of a certificate, in the way other programs print it.
fn fingerprint(certificate: &CertificateDer<'_>) -> String {
    let digits = hex(&Sha256::digest(certificate));
    let pairs: Vec<&str> = (0..digits.len())
        .step_by(2)
        .map(|at| &digits[at..at + 2])
        .collect();
    pairs.join(":")
}

impl ServerCertVerifier for Judge {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        between: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        staple: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let fingerprint = fingerprint(certificate);
        let (finding, answer) = if self.pinned.as_ref() == Some(&fingerprint) {
            (Finding::Pinned, Ok(ServerCertVerified::assertion()))
        } else {
            match self
                .known
                .verify_server_cert(certificate, between, name, staple, now)
            {
                Ok(verified) => (Finding::Verified, Ok(verified)),
                Err(_) if self.lenient => {
                    (Finding::Unverified, Ok(ServerCertVerified::assertion()))
                }
                Err(error) => {
                    let reason = error.to_string();
                    let reason = reason
                        .strip_prefix("invalid peer certificate: ")
                        .unwrap_or(&reason)
                        .to_owned();
                    (
                        Finding::Unknown {
                            fingerprint,
                            reason,
                        },
                        Err(error),
                    )
                }
            }
        };
        *self.found.lock().unwrap_or_else(PoisonError::into_inner) = Some(finding);
        answer
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn known(
    encryption: &Encryption,
    provider: &Arc<CryptoProvider>,
) -> Result<Arc<dyn ServerCertVerifier>> {
    let Some(pem) = &encryption.authorities else {
        return rustls_platform_verifier::Verifier::new(Arc::clone(provider))
            .map(|verifier| Arc::new(verifier) as Arc<dyn ServerCertVerifier>)
            .map_err(Problem::unreachable);
    };
    let mut roots = RootCertStore::empty();
    for certificate in CertificateDer::pem_slice_iter(pem) {
        let certificate = certificate
            .map_err(|error| Problem::refused(format!("The certificate file: {error}")))?;
        roots
            .add(certificate)
            .map_err(|error| Problem::refused(format!("The certificate file: {error}")))?;
    }
    if roots.is_empty() {
        return Err(Problem::refused(
            "The certificate file holds no certificate",
        ));
    }
    rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::clone(provider),
    )
    .build()
    .map(|verifier| verifier as Arc<dyn ServerCertVerifier>)
    .map_err(Problem::refused)
}

/// Starts the encryption on a road where both sides agreed on it.
pub(crate) async fn encrypt(
    road: Box<dyn Road>,
    name: &str,
    encryption: &Encryption,
) -> Result<(Box<dyn Road>, Protection)> {
    let provider = Arc::new(aws_lc_rs::default_provider());
    let judge = Arc::new(Judge {
        known: known(encryption, &provider)?,
        provider: Arc::clone(&provider),
        pinned: encryption.pinned.clone(),
        lenient: encryption.mode == Mode::Offered,
        found: Mutex::new(None),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(Problem::unreachable)?
        .dangerous()
        .with_custom_certificate_verifier(Arc::clone(&judge) as Arc<dyn ServerCertVerifier>)
        .with_no_client_auth();
    let server = ServerName::try_from(name.to_owned())
        .map_err(|_| Problem::refused(format!("{name} is no name a certificate can have")))?;
    let connected = TlsConnector::from(Arc::new(config))
        .connect(server, road)
        .await;
    let found = judge
        .found
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let stream = match (connected, &found) {
        (Ok(stream), _) => stream,
        (
            Err(_),
            Some(Finding::Unknown {
                fingerprint,
                reason,
            }),
        ) => {
            return Err(Problem::Certificate {
                fingerprint: fingerprint.clone(),
                name: name.to_owned(),
                reason: reason.clone(),
            });
        }
        (Err(error), _) => {
            return Err(Problem::Encryption {
                message: error.to_string(),
            });
        }
    };
    let version = match stream.get_ref().1.protocol_version() {
        Some(rustls::ProtocolVersion::TLSv1_3) => "TLS 1.3",
        Some(rustls::ProtocolVersion::TLSv1_2) => "TLS 1.2",
        _ => "TLS",
    }
    .to_owned();
    let protection = match found {
        Some(Finding::Verified) => Protection::Verified(version),
        Some(Finding::Pinned) => Protection::Pinned(version),
        _ => Protection::Unverified(version),
    };
    Ok((Box::new(stream), protection))
}
