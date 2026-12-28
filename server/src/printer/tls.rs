//! A printer pin is the complete trust anchor for one local TLS endpoint.
//! APNs and all other HTTPS connections use the system trust store.
use std::sync::Arc;

use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto::{
        WebPkiSupportedAlgorithms, aws_lc_rs, verify_tls12_signature, verify_tls13_signature,
    },
    pki_types::{CertificateDer, ServerName, UnixTime},
};
use sha2::{Digest, Sha256};
use x509_parser::prelude::*;

#[derive(Debug)]
struct PinnedCertificate {
    fingerprint: [u8; 32],
    supported: WebPkiSupportedAlgorithms,
}

pub fn pinned(fingerprint: [u8; 32]) -> Arc<ClientConfig> {
    let provider = aws_lc_rs::default_provider();
    let supported = provider.signature_verification_algorithms;
    Arc::new(
        ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("rustls supports TLS 1.2 and 1.3")
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedCertificate {
                fingerprint,
                supported,
            }))
            .with_no_client_auth(),
    )
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if Sha256::digest(end_entity.as_ref())[..] != self.fingerprint {
            return Err(Error::InvalidCertificate(CertificateError::UnknownIssuer));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        match verify_tls12_signature(message, cert, dss, &self.supported) {
            Ok(valid) => Ok(valid),
            Err(original) => {
                let (_, parsed) =
                    parse_x509_certificate(cert.as_ref()).map_err(|_| original.clone())?;
                if parsed.version() != X509Version::V1
                    || parsed.public_key().algorithm.algorithm.to_id_string()
                        != "1.2.840.113549.1.1.1"
                {
                    return Err(original);
                }
                let algorithm = match dss.scheme {
                    SignatureScheme::RSA_PKCS1_SHA256 => {
                        &ring::signature::RSA_PKCS1_2048_8192_SHA256
                    }
                    SignatureScheme::RSA_PKCS1_SHA384 => {
                        &ring::signature::RSA_PKCS1_2048_8192_SHA384
                    }
                    SignatureScheme::RSA_PKCS1_SHA512 => {
                        &ring::signature::RSA_PKCS1_2048_8192_SHA512
                    }
                    SignatureScheme::RSA_PSS_SHA256 => &ring::signature::RSA_PSS_2048_8192_SHA256,
                    SignatureScheme::RSA_PSS_SHA384 => &ring::signature::RSA_PSS_2048_8192_SHA384,
                    SignatureScheme::RSA_PSS_SHA512 => &ring::signature::RSA_PSS_2048_8192_SHA512,
                    _ => return Err(original),
                };
                ring::signature::UnparsedPublicKey::new(
                    algorithm,
                    &parsed.public_key().subject_public_key.data,
                )
                .verify(message, dss.signature())
                .map_err(|_| original)?;
                Ok(HandshakeSignatureValid::assertion())
            }
        }
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        verify_tls13_signature(message, cert, dss, &self.supported)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.supported.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
    use tokio_rustls::{TlsAcceptor, TlsConnector};

    #[tokio::test]
    async fn only_the_pinned_leaf_can_complete_a_handshake() {
        let cert = rcgen::generate_simple_self_signed(vec!["printer.local".into()]).unwrap();
        let pin: [u8; 32] = Sha256::digest(cert.cert.der()).into();
        let key = PrivatePkcs8KeyDer::from(cert.signing_key.serialize_der());
        let server = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert.cert.der().clone()], key.into())
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(server));
        for expected in [pin, [42; 32]] {
            let (a, b) = tokio::io::duplex(8192);
            let connector = TlsConnector::from(pinned(expected));
            let (client, _) = tokio::join!(
                connector.connect("printer.local".try_into().unwrap(), a),
                acceptor.accept(b)
            );
            assert_eq!(client.is_ok(), expected == pin);
        }
    }
}
