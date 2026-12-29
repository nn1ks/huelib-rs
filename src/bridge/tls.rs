use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{CertificateError, ClientConfig, DigitallySignedStruct, SignatureScheme};

use crate::{Error, Result};

/// Checks the bridge by comparing its certificate with a known one.
///
/// The usual checks can't be used: a bridge is addressed by IP, while its certificate only names
/// the bridge id, and is issued by a private authority (or by the bridge itself on older firmware).
#[derive(Debug)]
struct BridgeVerifier {
    provider: Arc<CryptoProvider>,
    /// The only certificate to accept, `None` to accept any.
    expected: Option<CertificateDer<'static>>,
    /// The certificate the bridge presented.
    presented: Mutex<Option<CertificateDer<'static>>>,
}

impl ServerCertVerifier for BridgeVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if let Ok(mut presented) = self.presented.lock() {
            *presented = Some(end_entity.clone().into_owned());
        }
        match &self.expected {
            Some(expected) if expected != end_entity => {
                Err(CertificateError::ApplicationVerificationFailure.into())
            }
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    // The signatures prove that the peer holds the private key of the certificate it presented.
    // Without them anyone could replay the certificate, so they are always checked.
    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls12_signature(message, cert, dss, algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        let algorithms = &self.provider.signature_verification_algorithms;
        verify_tls13_signature(message, cert, dss, algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn agent_with_verifier(
    expected: Option<&[u8]>,
    timeout: Duration,
) -> (ureq::Agent, Arc<BridgeVerifier>) {
    let provider = Arc::new(ring::default_provider());
    let verifier = Arc::new(BridgeVerifier {
        provider: provider.clone(),
        expected: expected.map(|der| CertificateDer::from(der.to_vec())),
        presented: Mutex::new(None),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions")
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    let agent = ureq::AgentBuilder::new()
        .tls_config(Arc::new(config))
        .https_only(true)
        .redirects(0)
        .timeout(timeout)
        .build();
    (agent, verifier)
}

/// Returns a HTTPS client that only talks to the bridge with the given DER encoded certificate.
pub(crate) fn agent(certificate: &[u8], timeout: Duration) -> ureq::Agent {
    agent_with_verifier(Some(certificate), timeout).0
}

/// Returns the DER encoded certificate that a bridge presents, without checking it.
///
/// Call this once when pairing, store the certificate, and pass it to [`register_user`] and
/// [`Bridge::new`]: they refuse to talk to anything that presents a different one.
///
/// [`register_user`]: crate::bridge::register_user
/// [`Bridge::new`]: crate::Bridge::new
pub fn fetch_certificate(ip_address: IpAddr, timeout: Duration) -> Result<Vec<u8>> {
    let (agent, verifier) = agent_with_verifier(None, timeout);
    agent.get(&api_url(ip_address, "/config")).call()?;
    let presented = verifier.presented.lock().ok().and_then(|mut p| p.take());
    presented
        .map(|certificate| certificate.to_vec())
        .ok_or(Error::GetCertificate)
}

/// Returns the url of the API of a bridge, `suffix` starts with a slash or is empty.
pub(crate) fn api_url(ip_address: IpAddr, suffix: &str) -> String {
    // `SocketAddr` puts the brackets around IPv6 addresses.
    let address = std::net::SocketAddr::new(ip_address, 443);
    format!("https://{}/api{}", address, suffix)
}

/// Whether the request failed because the bridge presented an unexpected certificate.
pub(crate) fn is_certificate_mismatch(error: &ureq::Error) -> bool {
    let mut source = std::error::Error::source(error);
    while let Some(e) = source {
        // An `io::Error` skips the error it wraps in `source()`, so look inside.
        let wrapped = e.downcast_ref::<std::io::Error>().and_then(|e| e.get_ref());
        let tls_error = match wrapped {
            Some(e) => e.downcast_ref::<rustls::Error>(),
            None => e.downcast_ref::<rustls::Error>(),
        };
        if let Some(rustls::Error::InvalidCertificate(_)) = tls_error {
            return true;
        }
        source = e.source();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::PrivatePkcs8KeyDer;
    use rustls::{ServerConfig, ServerConnection, StreamOwned};
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread::JoinHandle;

    struct Identity {
        certificate: Vec<u8>,
        key: Vec<u8>,
    }

    /// Like a real bridge: the certificate does not name the IP address and nobody trusted issued it.
    fn identity() -> Identity {
        let generated =
            rcgen::generate_simple_self_signed(vec!["ecb5fafffe000000".into()]).unwrap();
        Identity {
            certificate: generated.cert.der().to_vec(),
            key: generated.signing_key.serialize_der(),
        }
    }

    /// Serves one request presenting `certificate`, signing with `key`. Returns the url and what
    /// the server could read of the request.
    fn serve(certificate: &[u8], key: &[u8]) -> (String, JoinHandle<String>) {
        let certified = rustls::sign::CertifiedKey::new(
            vec![CertificateDer::from(certificate.to_vec())],
            ring::sign::any_supported_type(&PrivatePkcs8KeyDer::from(key.to_vec()).into()).unwrap(),
        );
        // The bridge only supports TLS 1.2.
        let config = ServerConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_protocol_versions(&[&rustls::version::TLS12])
            .unwrap()
            .with_no_client_auth()
            .with_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(certified)));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "https://{}/api/secret/lights",
            listener.local_addr().unwrap()
        );
        let server = std::thread::spawn(move || {
            let (socket, _) = listener.accept().unwrap();
            let connection = ServerConnection::new(Arc::new(config)).unwrap();
            let mut stream = StreamOwned::new(connection, socket);
            let mut request = vec![0; 4096];
            let length = stream.read(&mut request).unwrap_or(0);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
            String::from_utf8_lossy(&request[..length]).into_owned()
        });
        (url, server)
    }

    const TIMEOUT: Duration = Duration::from_secs(5);

    #[test]
    fn talks_to_the_known_bridge() {
        let bridge = identity();
        let (url, server) = serve(&bridge.certificate, &bridge.key);
        let response = agent(&bridge.certificate, TIMEOUT)
            .get(&url)
            .call()
            .unwrap();
        assert_eq!(response.status(), 200);
        assert!(server.join().unwrap().starts_with("GET /api/secret/lights"));
    }

    #[test]
    fn refuses_another_certificate_before_sending_the_username() {
        let (bridge, impostor) = (identity(), identity());
        let (url, server) = serve(&impostor.certificate, &impostor.key);
        let error = agent(&bridge.certificate, TIMEOUT)
            .get(&url)
            .call()
            .unwrap_err();
        assert!(matches!(Error::from(error), Error::CertificateMismatch));
        assert_eq!(server.join().unwrap(), "");
    }

    #[test]
    fn refuses_a_replayed_certificate_without_its_key() {
        let (bridge, impostor) = (identity(), identity());
        let (url, server) = serve(&bridge.certificate, &impostor.key);
        assert!(agent(&bridge.certificate, TIMEOUT)
            .get(&url)
            .call()
            .is_err());
        assert_eq!(server.join().unwrap(), "");
    }

    #[test]
    fn never_uses_plain_http() {
        let result = agent(&identity().certificate, TIMEOUT)
            .get("http://127.0.0.1:9/")
            .call();
        assert!(matches!(result, Err(e) if e.kind() == ureq::ErrorKind::InsecureRequestHttpsOnly));
    }

    #[test]
    fn builds_urls_for_both_ip_versions() {
        assert_eq!(
            api_url("10.0.0.2".parse().unwrap(), ""),
            "https://10.0.0.2:443/api"
        );
        assert_eq!(
            api_url("::1".parse().unwrap(), "/config"),
            "https://[::1]:443/api/config"
        );
    }
}
