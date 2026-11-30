//! Automatically generated leaf identities for the authenticated Handy Desk enrollment flow.

use base64::{Engine, engine::general_purpose::STANDARD};
use rcgen::{CertifiedKey, generate_simple_self_signed};
use ring::digest::{SHA256, digest};
use rustls::{
    crypto::ring::default_provider,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    sign,
};
use zeroize::Zeroizing;

const MAX_PEM_BYTES: usize = 16 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Could not generate an Handy Desk device certificate")]
    Generate(#[from] rcgen::Error),
    #[error("Invalid Handy Desk device certificate or private key")]
    Pem,
    #[error("Handy Desk device certificate does not match its private key")]
    Key(#[from] rustls::Error),
}

pub struct Identity {
    certificate_pem: String,
    private_key_pem: Zeroizing<String>,
    certificate: CertificateDer<'static>,
    private_key: PrivateKeyDer<'static>,
}

impl Identity {
    pub fn generate() -> Result<Self, Error> {
        let CertifiedKey { cert, key_pair } =
            generate_simple_self_signed(vec!["xscc-device".to_owned()])?;
        let certificate_pem = pem("CERTIFICATE", cert.der());
        let private_key_pem = Zeroizing::new(pem("PRIVATE KEY", key_pair.serialized_der()));
        Self::from_pem(certificate_pem, private_key_pem)
    }

    pub fn from_pem(
        certificate_pem: String,
        private_key_pem: Zeroizing<String>,
    ) -> Result<Self, Error> {
        if certificate_pem.len() > MAX_PEM_BYTES || private_key_pem.len() > MAX_PEM_BYTES {
            return Err(Error::Pem);
        }
        let mut certificates = CertificateDer::pem_slice_iter(certificate_pem.as_bytes());
        let certificate = certificates
            .next()
            .ok_or(Error::Pem)?
            .map_err(|_| Error::Pem)?;
        if certificates.next().is_some() {
            return Err(Error::Pem);
        }
        let private_key =
            PrivateKeyDer::from_pem_slice(private_key_pem.as_bytes()).map_err(|_| Error::Pem)?;
        sign::CertifiedKey::from_der(
            vec![certificate.clone()],
            private_key.clone_key(),
            &default_provider(),
        )?;
        Ok(Self {
            certificate_pem,
            private_key_pem,
            certificate,
            private_key,
        })
    }

    pub fn certificate_pem(&self) -> &str {
        &self.certificate_pem
    }

    pub fn certificate_der(&self) -> CertificateDer<'static> {
        self.certificate.clone()
    }

    pub fn certificate_sha256(&self) -> String {
        let fingerprint = digest(&SHA256, &self.certificate);
        fingerprint
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    pub fn private_key_der(&self) -> PrivateKeyDer<'static> {
        self.private_key.clone_key()
    }

    pub fn private_key_pem(&self) -> &str {
        &self.private_key_pem
    }
}

fn pem(label: &str, der: &[u8]) -> String {
    use std::fmt::Write as _;

    let encoded = Zeroizing::new(STANDARD.encode(der));
    let mut text = format!("-----BEGIN {label}-----\n");
    for line in (0..encoded.len()).step_by(64) {
        text.push_str(&encoded[line..(line + 64).min(encoded.len())]);
        text.push('\n');
    }
    let _ = writeln!(text, "-----END {label}-----");
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_identity_round_trips_and_rejects_an_unrelated_private_key() {
        let original = Identity::generate().unwrap();
        let restored = Identity::from_pem(
            original.certificate_pem().to_owned(),
            Zeroizing::new(original.private_key_pem().to_owned()),
        )
        .unwrap();
        assert_eq!(original.certificate_sha256(), restored.certificate_sha256());
        let unrelated = Identity::generate().unwrap();
        assert!(
            Identity::from_pem(
                original.certificate_pem().to_owned(),
                Zeroizing::new(unrelated.private_key_pem().to_owned()),
            )
            .is_err()
        );
    }
}
