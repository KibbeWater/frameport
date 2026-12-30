//! The device's long-lived key and where it is kept.

use frameport_core::{Digest, Error, ErrorCode, PeerId, Result, Stage};
use rcgen::{CertificateParams, DnType, KeyPair, PKCS_ED25519};
use rustls::{
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    server::ParsedCertificate,
};
use std::sync::Mutex;
use zeroize::Zeroizing;

/// Holds one secret in protected storage.
///
/// Implementations must fail when protection is unavailable. They must never
/// fall back to a plain file.
pub trait SecretStore: Send + Sync {
    /// `None` means that nothing was stored yet.
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>>;
    fn save(&self, secret: &[u8]) -> Result<()>;
}

/// macOS Keychain or Windows Credential Manager.
///
/// The system may show an unlock or permission dialog, so calls can block.
pub struct KeyringStore {
    account: String,
}

impl KeyringStore {
    const SERVICE: &'static str = "Frameport device identity";

    /// `account` separates installations that share one signed-in user.
    pub fn new(account: impl Into<String>) -> Self {
        Self { account: account.into() }
    }

    #[cfg(target_os = "macos")]
    fn entry(&self) -> keyring_core::Result<keyring_core::Entry> {
        use keyring_core::api::CredentialStoreApi;
        apple_native_keyring_store::keychain::Store::new()?.build(Self::SERVICE, &self.account, None)
    }

    #[cfg(windows)]
    fn entry(&self) -> keyring_core::Result<keyring_core::Entry> {
        use keyring_core::api::CredentialStoreApi;
        // The default persistence roams with a domain account, which would
        // give two computers the same identity.
        let modifiers = std::collections::HashMap::from([("persistence", "Local")]);
        windows_native_keyring_store::Store::new()?.build(Self::SERVICE, &self.account, Some(&modifiers))
    }

    #[cfg(not(any(target_os = "macos", windows)))]
    fn entry(&self) -> keyring_core::Result<keyring_core::Entry> {
        Err(keyring_core::Error::NotSupportedByStore(format!(
            "{} for {} needs macOS or Windows",
            Self::SERVICE,
            self.account
        )))
    }
}

impl SecretStore for KeyringStore {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>> {
        match self.entry().and_then(|e| e.get_secret()) {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(e) => Err(storage_error(&e)),
        }
    }

    fn save(&self, secret: &[u8]) -> Result<()> {
        self.entry().and_then(|e| e.set_secret(secret)).map_err(|e| storage_error(&e))
    }
}

fn storage_error(e: &keyring_core::Error) -> Error {
    // Some variants carry the secret or a platform message, so only the kind is reported.
    let (code, message) = match e {
        keyring_core::Error::NoStorageAccess(_) => (
            ErrorCode::AuthorizationRequired,
            "Frameport cannot open the system's secure storage. Unlock it, allow Frameport and try again.",
        ),
        keyring_core::Error::NotSupportedByStore(_) | keyring_core::Error::NoDefaultStore => (
            ErrorCode::Internal,
            "This system has no supported secure storage, so Frameport cannot keep a device identity.",
        ),
        _ => (
            ErrorCode::Internal,
            "The system's secure storage reported a failure. Check Keychain Access or Credential Manager.",
        ),
    };
    Error::new(code, Stage::Preflight, message)
}

/// Keeps the secret in memory only. For tests.
#[derive(Default)]
pub struct MemoryStore(Mutex<Option<Zeroizing<Vec<u8>>>>);

impl SecretStore for MemoryStore {
    fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn save(&self, secret: &[u8]) -> Result<()> {
        *self.0.lock().unwrap() = Some(Zeroizing::new(secret.to_vec()));
        Ok(())
    }
}

/// An Ed25519 key with a self-signed certificate that names nobody.
#[derive(Clone)]
pub struct Identity {
    certificate: CertificateDer<'static>,
    key: Zeroizing<Vec<u8>>,
    peer_id: PeerId,
}

impl Identity {
    /// Loads the stored key, or creates and stores one on first use. An
    /// unreadable key is an error, because replacing it would end every pairing.
    pub fn load_or_create(store: &dyn SecretStore) -> Result<Self> {
        if let Some(key) = store.load()? {
            return Self::from_key(key);
        }
        let identity = Self::generate()?;
        store.save(&identity.key)?;
        Ok(identity)
    }

    pub fn generate() -> Result<Self> {
        let key = KeyPair::generate_for(&PKCS_ED25519).map_err(|_| broken("could not be created"))?;
        Self::from_key(Zeroizing::new(key.serialize_der()))
    }

    fn from_key(key: Zeroizing<Vec<u8>>) -> Result<Self> {
        let pair =
            KeyPair::from_pkcs8_der_and_sign_algo(&PrivatePkcs8KeyDer::from(key.as_slice()), &PKCS_ED25519)
                .map_err(|_| broken("is damaged. Remove it from secure storage and pair again"))?;
        let mut params = CertificateParams::default();
        params.distinguished_name.push(DnType::CommonName, "Frameport");
        let certificate = params
            .self_signed(&pair)
            .map_err(|_| broken("could not be turned into a certificate"))?
            .der()
            .clone();
        let peer_id = peer_id_of(&certificate).map_err(|_| broken("produced an unusable certificate"))?;
        Ok(Self { certificate, key, peer_id })
    }

    pub fn peer_id(&self) -> &PeerId {
        &self.peer_id
    }

    pub(crate) fn certificate(&self) -> &CertificateDer<'static> {
        &self.certificate
    }

    pub(crate) fn private_key(&self) -> PrivateKeyDer<'static> {
        PrivatePkcs8KeyDer::from(self.key.to_vec()).into()
    }

    pub(crate) fn authenticate(&self, host: &str, nonce: &str) -> Result<frameport_rendezvous::Client> {
        if nonce.len() != 64 || !nonce.bytes().all(|c| c.is_ascii_hexdigit()) {
            return Err(Error::invalid("Invalid coordinator challenge."));
        }
        let key = PrivatePkcs8KeyDer::from(self.key.as_slice());
        let signer = rustls::crypto::aws_lc_rs::sign::any_eddsa_type(&key)
            .map_err(|_| broken("could not be loaded"))?;
        let signer = signer
            .choose_scheme(&[rustls::SignatureScheme::ED25519])
            .ok_or_else(|| broken("could not sign"))?;
        let message = frameport_rendezvous::proof(host, nonce, self.peer_id.as_str());
        let signature = signer.sign(&message).map_err(|_| broken("could not sign"))?;
        let pair = KeyPair::from_pkcs8_der_and_sign_algo(&key, &PKCS_ED25519)
            .map_err(|_| broken("could not be loaded"))?;
        Ok(frameport_rendezvous::Client::Authenticate {
            public_key: hex::encode(pair.public_key_raw()),
            signature: hex::encode(signature),
        })
    }
}

fn broken(what: &str) -> Error {
    Error::new(ErrorCode::Internal, Stage::Preflight, format!("The device identity {what}."))
}

/// Hashes the public key, so a renewed certificate keeps the same ID.
pub(crate) fn peer_id_of(certificate: &CertificateDer<'_>) -> Result<PeerId, rustls::Error> {
    let spki = ParsedCertificate::try_from(certificate)?.subject_public_key_info();
    Ok(PeerId(format!("{}{}", PeerId::PREFIX, Digest::of(&spki).hex())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coordinator_uses_the_peer_certificate_identity() {
        let device = Identity::generate().unwrap();
        let nonce = "ef".repeat(32);
        let frameport_rendezvous::Client::Authenticate { public_key, signature } =
            device.authenticate("example.org", &nonce).unwrap()
        else {
            panic!()
        };
        let mut spki = hex::decode("302a300506032b6570032100").unwrap();
        spki.extend(hex::decode(public_key).unwrap());
        assert_eq!(device.peer_id().as_str(), format!("peer_{}", Digest::of(&spki).hex()));
        assert_eq!(hex::decode(signature).unwrap().len(), 64);
        assert!(device.authenticate("example.org", "wrong").is_err());
    }

    #[test]
    fn identity_survives_a_restart() {
        let store = MemoryStore::default();
        let first = Identity::load_or_create(&store).unwrap();
        let second = Identity::load_or_create(&store).unwrap();
        assert_eq!(first.peer_id(), second.peer_id());
        assert_ne!(first.peer_id(), Identity::generate().unwrap().peer_id());
        assert_eq!(first.peer_id().as_str().len(), "peer_".len() + 64);
    }

    #[test]
    fn damaged_key_is_not_replaced() {
        let store = MemoryStore::default();
        store.save(b"garbage").unwrap();
        assert!(Identity::load_or_create(&store).is_err());
        assert_eq!(store.load().unwrap().unwrap().as_slice(), b"garbage");
    }

    #[test]
    fn unavailable_storage_is_an_error() {
        struct Locked;
        impl SecretStore for Locked {
            fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>> {
                Err(storage_error(&keyring_core::Error::NoStorageAccess("locked".into())))
            }
            fn save(&self, _: &[u8]) -> Result<()> {
                unreachable!("must not try to write after a failed read")
            }
        }
        let e = Identity::load_or_create(&Locked).err().unwrap();
        assert_eq!(e.code, ErrorCode::AuthorizationRequired);
    }
}
