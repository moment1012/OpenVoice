use crate::{accounts::hex, Result};
use ed25519_dalek::{pkcs8::EncodePrivateKey, Signer};
use rcgen::{CertificateParams, PublicKeyData};
use sha2::{Digest, Sha256};
use std::{fs, io::Write, path::Path};

struct Identity(ed25519_dalek::SigningKey, ed25519_dalek::VerifyingKey);
impl PublicKeyData for Identity {
    fn der_bytes(&self) -> &[u8] {
        self.1.as_bytes()
    }
    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ED25519
    }
}
impl rcgen::SigningKey for Identity {
    fn sign(&self, msg: &[u8]) -> std::result::Result<Vec<u8>, rcgen::Error> {
        Ok(self.0.sign(msg).to_bytes().to_vec())
    }
}
pub fn load(dir: &Path) -> Result<(rustls::ServerConfig, String)> {
    let path = dir.join("identity.key");
    let bytes = match fs::read(&path) {
        Ok(v) => v.try_into().map_err(|_| "invalid identity.key")?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let bytes = voice_server::random();
            let mut options = fs::OpenOptions::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut file = options.write(true).create_new(true).open(path)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
            bytes
        }
        Err(e) => return Err(e.into()),
    };
    let signing = ed25519_dalek::SigningKey::from_bytes(&bytes);
    let key = Identity(signing.clone(), signing.verifying_key());
    let pin = hex(&Sha256::digest(key.subject_public_key_info()).into());
    let mut params = CertificateParams::new(vec!["open-voice.local".into()])?;
    params.serial_number = Some(rcgen::SerialNumber::from_slice(
        &voice_server::random::<16>(),
    ));
    let cert = params.self_signed(&key)?;
    let der = signing.to_pkcs8_der().map_err(|_| "invalid signing key")?;
    let config = rustls::ServerConfig::builder_with_provider(rustls_rustcrypto::provider().into())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            rustls::pki_types::PrivatePkcs8KeyDer::from(der.as_bytes().to_vec()).into(),
        )?;
    Ok((config, pin))
}
