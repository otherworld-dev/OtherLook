//! TLS on Android: rustls (with ring), checked by Android itself where we can hand it the
//! check, and against the device's trusted certificate authorities where we can't.
//!
//! Desktop builds use the OS TLS stack through native-tls; Android has no OpenSSL to link
//! against, so IMAP, SMTP and Nextcloud connections go through rustls here instead.
//!
//! - IMAP, Nextcloud and OAuth (rustls configs we build) use rustls-platform-verifier, which
//!   asks Android's own certificate verifier: the system CAs, CAs the user installed (the
//!   app's network security config trusts them), revocation where Android checks it. The app
//!   sets it up through JNI at start ([`use_platform_verifier`]).
//! - SMTP goes through lettre, which builds its own rustls config and can't take a custom
//!   verifier on Android, so it gets a root store instead: the CAs Android trusts, system
//!   and user-installed, as the app reads them from the `AndroidCAStore` keystore
//!   ([`set_trusted_roots`]).
//!
//! If the app couldn't set either up, both fall back to the system CA files
//! (`/apex/com.android.conscrypt/cacerts` from Android 14, `/system/etc/security/cacerts`
//! before), then to the Mozilla roots in `webpki-roots`. "Accept invalid certificates"
//! still skips the checks for a server whose certificate nothing vouches for.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{verify_tls12_signature, verify_tls13_signature, CryptoProvider};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};

const SYSTEM_CA_DIRS: &[&str] = &["/apex/com.android.conscrypt/cacerts", "/system/etc/security/cacerts"];

/// The CAs Android trusts (system and user-installed, DER), read by the app at start.
static TRUSTED_ROOTS: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
/// The app has set up rustls-platform-verifier (it needs a JVM and a context first).
static PLATFORM_VERIFIER: AtomicBool = AtomicBool::new(false);

/// Hands over the certificate authorities Android trusts (system and user-installed, DER
/// encoded) for SMTP, and for anything else if the platform verifier isn't set up. Only
/// the first call counts.
pub fn set_trusted_roots(der: Vec<Vec<u8>>) {
    let certs: Vec<CertificateDer<'static>> = der.into_iter().map(CertificateDer::from).collect();
    if !certs.is_empty() {
        log::info!("TLS: {} trusted CA certificates from Android", certs.len());
        let _ = TRUSTED_ROOTS.set(certs);
    }
}

/// Says rustls-platform-verifier is set up, so connections can be checked by Android.
pub fn use_platform_verifier() {
    PLATFORM_VERIFIER.store(true, Ordering::SeqCst);
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The CA certificates Android trusts if the app read them, else the system CA files, DER
/// encoded. Each file in the CA folder is one PEM
/// certificate (followed by a text dump of it, which the PEM reader skips).
pub(crate) fn system_roots() -> &'static [CertificateDer<'static>] {
    if let Some(trusted) = TRUSTED_ROOTS.get() {
        return trusted;
    }
    static ROOTS: OnceLock<Vec<CertificateDer<'static>>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        use rustls::pki_types::pem::PemObject;
        for dir in SYSTEM_CA_DIRS {
            let Ok(entries) = std::fs::read_dir(dir) else { continue };
            let certs: Vec<_> = entries
                .flatten()
                .filter_map(|e| std::fs::read(e.path()).ok())
                .filter_map(|pem| CertificateDer::from_pem_slice(&pem).ok())
                .collect();
            if !certs.is_empty() {
                log::info!("TLS: {} system CA certificates from {dir}", certs.len());
                return certs;
            }
        }
        log::warn!("TLS: no system CA certificates found; using the built-in Mozilla roots");
        Vec::new()
    })
}

fn root_store() -> RootCertStore {
    let mut store = RootCertStore::empty();
    let system = system_roots();
    if system.is_empty() {
        store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    } else {
        store.add_parsable_certificates(system.iter().cloned());
    }
    store
}

/// A client config for IMAP and HTTPS. `accept_invalid_certs` skips certificate and name
/// checks (the account's "Accept invalid certificates"), but still checks the handshake
/// signatures, so the connection is encrypted to whoever holds the presented key.
pub(crate) fn client_config(accept_invalid_certs: bool) -> ClientConfig {
    let provider = provider();
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .expect("ring supports the default TLS versions");
    if accept_invalid_certs {
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(AcceptAnyCert(provider)))
            .with_no_client_auth()
    } else if let Some(verifier) = platform_verifier(&provider) {
        builder.dangerous().with_custom_certificate_verifier(verifier).with_no_client_auth()
    } else {
        builder.with_root_certificates(root_store()).with_no_client_auth()
    }
}

/// Android's own certificate check, if the app has set it up.
fn platform_verifier(provider: &Arc<CryptoProvider>) -> Option<Arc<dyn ServerCertVerifier>> {
    if !PLATFORM_VERIFIER.load(Ordering::SeqCst) {
        return None;
    }
    match rustls_platform_verifier::Verifier::new(provider.clone()) {
        Ok(v) => Some(Arc::new(v)),
        Err(e) => {
            log::warn!("TLS: Android's certificate verifier isn't available ({e}); using the trusted CA list");
            None
        }
    }
}

/// SMTP's TLS settings: lettre builds its own rustls config, so it gets the same roots.
pub(crate) fn smtp_params(
    host: &str,
    accept_invalid_certs: bool,
) -> Result<lettre::transport::smtp::client::TlsParameters, lettre::transport::smtp::Error> {
    use lettre::transport::smtp::client::{Certificate, CertificateStore, TlsParameters};
    let mut builder = TlsParameters::builder(host.to_string())
        .dangerous_accept_invalid_certs(accept_invalid_certs)
        .dangerous_accept_invalid_hostnames(accept_invalid_certs);
    let system = system_roots();
    if system.is_empty() {
        builder = builder.certificate_store(CertificateStore::WebpkiRoots);
    } else {
        builder = builder.certificate_store(CertificateStore::None);
        for c in system {
            if let Ok(cert) = Certificate::from_der(c.to_vec()) {
                builder = builder.add_root_certificate(cert);
            }
        }
    }
    builder.build()
}

#[derive(Debug)]
struct AcceptAnyCert(Arc<CryptoProvider>);

impl ServerCertVerifier for AcceptAnyCert {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
