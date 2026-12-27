use frameport_core::{Error, ErrorCode, Stage};
use rusqlite::ErrorCode as Sqlite;

/// Failure inside a database closure. Becomes a `core::Error` at the crate boundary.
#[derive(Debug)]
pub(crate) enum Fault {
    Core(Error),
    Sql(rusqlite::Error),
    Json(serde_json::Error),
}

pub(crate) type Outcome<T> = Result<T, Fault>;

impl From<Error> for Fault {
    fn from(e: Error) -> Self {
        Self::Core(e)
    }
}
impl From<rusqlite::Error> for Fault {
    fn from(e: rusqlite::Error) -> Self {
        Self::Sql(e)
    }
}
impl From<serde_json::Error> for Fault {
    fn from(e: serde_json::Error) -> Self {
        Self::Json(e)
    }
}

impl From<Fault> for Error {
    fn from(fault: Fault) -> Self {
        // SQLite's own messages can contain the database path, so only codes are reported.
        match fault {
            Fault::Core(e) => e,
            Fault::Json(e) => {
                tracing::error!(error = %e, "unreadable database record");
                Error::internal(
                    "A stored record cannot be read by this version. Install the newest Frameport version.",
                )
            }
            Fault::Sql(e) => match e.sqlite_error_code() {
                Some(Sqlite::DiskFull) => Error::new(
                    ErrorCode::InsufficientDisk,
                    Stage::Request,
                    "The disk is full. Free some space and try again.",
                ),
                Some(Sqlite::DatabaseCorrupt | Sqlite::NotADatabase) => Error::internal(
                    "The state database is damaged. Stop Frameport and restore a backup of state.sqlite.",
                ),
                Some(Sqlite::DatabaseBusy | Sqlite::DatabaseLocked) => {
                    Error::internal("The state database is in use by another process. Try again.")
                        .retryable(true)
                }
                Some(Sqlite::ReadOnly | Sqlite::CannotOpen | Sqlite::PermissionDenied) => Error::internal(
                    "The state database cannot be opened for writing. Check the data directory's permissions.",
                ),
                Some(code) => Error::internal(format!("State database error: {code:?}.")),
                None => {
                    tracing::error!(error = %e, "unexpected database error");
                    Error::internal("State database error.")
                }
            },
        }
    }
}
