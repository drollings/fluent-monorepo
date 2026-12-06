//! Concrete capability tokens for filesystem, network, and database access.
//! Used with `CapabilitySet` to gate I/O operations.

use fluent_wvr::CapabilitySet;

use crate::io::fs::FsCapability;
#[cfg(feature = "net")]
use crate::io::net::NetCapability;

/// Returns a `CapabilitySet` pre-populated with Fs and (with the default
/// `net` feature) Net capabilities.
/// DbCapability requires a path to open, so it's never included by default.
pub fn default_capability_set() -> CapabilitySet {
    #[cfg(feature = "net")]
    {
        CapabilitySet::new()
            .with(FsCapability::new())
            .with(NetCapability::new())
    }
    #[cfg(not(feature = "net"))]
    {
        CapabilitySet::new().with(FsCapability::new())
    }
}

/// Returns a `CapabilitySet` with Fs, Net, and Db capabilities.
///
/// `DbCapability` is provided by `fluent-db`; the error taxonomy is
/// `fluent_db::error::DbError`.
#[cfg(feature = "db")]
pub fn capability_set_with_db(path: &str) -> Result<CapabilitySet, fluent_db::error::DbError> {
    let db = crate::io::db::DbCapability::open(path)?;
    Ok(CapabilitySet::new()
        .with(FsCapability::new())
        .with(NetCapability::new())
        .with(db))
}
