//! Identifiers. All are opaque strings on the wire.

use rand::Rng;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

const ALPHABET: &[u8] = b"0123456789abcdefghjkmnpqrstvwxyz";

fn random_suffix() -> String {
    let mut rng = rand::rng();
    (0..12).map(|_| ALPHABET[rng.random_range(0..ALPHABET.len())] as char).collect()
}

macro_rules! id {
    ($(#[$doc:meta])* $name:ident, $prefix:literal) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub const PREFIX: &'static str = $prefix;
            pub fn generate() -> Self {
                Self(format!("{}{}", $prefix, random_suffix()))
            }
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
        impl From<&str> for $name {
            fn from(v: &str) -> Self {
                Self(v.to_owned())
            }
        }
        impl From<String> for $name {
            fn from(v: String) -> Self {
                Self(v)
            }
        }
    };
}

id!(
    /// One shot in the queue.
    JobId,
    "job_"
);
id!(
    /// An ordered group of jobs submitted together.
    BatchId,
    "batch_"
);
id!(
    /// A named, editable profile.
    ProfileId,
    "prof_"
);
id!(
    /// A pending or decided permission request on a worker.
    ApprovalId,
    "appr_"
);
id!(
    /// Hex BLAKE3 hash of a peer's public key.
    PeerId,
    "peer_"
);

/// Content address: `b3:` followed by 64 lowercase hex digits.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String", extend("pattern" = "^b3:[0-9a-f]{64}$"))]
pub struct Digest(String);

impl Digest {
    pub fn of(bytes: &[u8]) -> Self {
        Self::from_hash(blake3::hash(bytes))
    }
    pub fn from_hash(hash: blake3::Hash) -> Self {
        Self(format!("b3:{}", hash.to_hex()))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
    /// The hex part, which is safe as a file name.
    pub fn hex(&self) -> &str {
        &self.0[3..]
    }
}

impl TryFrom<String> for Digest {
    type Error = String;
    fn try_from(v: String) -> Result<Self, String> {
        let ok = v
            .strip_prefix("b3:")
            .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        if ok { Ok(Self(v)) } else { Err("expected b3:<64 lowercase hex digits>".into()) }
    }
}
impl FromStr for Digest {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        s.to_owned().try_into()
    }
}
impl From<Digest> for String {
    fn from(v: Digest) -> Self {
        v.0
    }
}
impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Position in the service event journal, written as `evt_<n>`. Strictly increasing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String", extend("pattern" = "^evt_[0-9]+$"))]
pub struct Cursor(pub u64);

impl TryFrom<String> for Cursor {
    type Error = String;
    fn try_from(v: String) -> Result<Self, String> {
        v.parse()
    }
}
impl FromStr for Cursor {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        s.strip_prefix("evt_")
            .and_then(|n| n.parse().ok())
            .map(Self)
            .ok_or_else(|| "expected evt_<number>".to_owned())
    }
}
impl From<Cursor> for String {
    fn from(v: Cursor) -> Self {
        v.to_string()
    }
}
impl fmt::Display for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "evt_{}", self.0)
    }
}
