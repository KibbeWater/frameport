//! Keeps tests away from the user's keychain and off the network.
//!
//! Debug builds read the variable below. Release builds do not contain the
//! file store and refuse to do anything while the variable is set, so nobody
//! can weaken them without noticing.

use frameport_core::Result;
use frameport_service::RunOptions;

/// File for the device key. The service then only listens on this machine.
const VARIABLE: &str = "FRAMEPORT_TEST_ONLY_IDENTITY_FILE";

#[cfg(debug_assertions)]
pub fn check() -> Result<()> {
    Ok(())
}

#[cfg(not(debug_assertions))]
pub fn check() -> Result<()> {
    match std::env::var_os(VARIABLE) {
        None => Ok(()),
        Some(_) => Err(frameport_core::Error::invalid(format!(
            "{VARIABLE} is only for test builds. Unset it. This build keeps the device key in the system's \
             secure storage."
        ))),
    }
}

#[cfg(not(debug_assertions))]
pub fn apply(_: &mut RunOptions) {}

#[cfg(debug_assertions)]
pub fn apply(options: &mut RunOptions) {
    if let Some(path) = std::env::var_os(VARIABLE) {
        options.secrets = Some(std::sync::Arc::new(file::Store(path.into())));
        options.network.listen = (std::net::Ipv4Addr::LOCALHOST, 0).into();
    }
}

#[cfg(debug_assertions)]
mod file {
    use frameport_core::Result;
    use frameport_net::SecretStore;
    use std::{
        fs::{self, File},
        io::{ErrorKind, Write},
        path::PathBuf,
    };
    use zeroize::Zeroizing;

    pub struct Store(pub PathBuf);

    impl SecretStore for Store {
        fn load(&self) -> Result<Option<Zeroizing<Vec<u8>>>> {
            match fs::read(&self.0) {
                Ok(key) => Ok(Some(Zeroizing::new(key))),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e.into()),
            }
        }

        fn save(&self, secret: &[u8]) -> Result<()> {
            Ok(File::create_new(&self.0)?.write_all(secret)?)
        }
    }
}
