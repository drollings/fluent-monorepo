pub mod schema;

pub use crate::vector_store::{SearchResult, VectorDbError, VectorDocStore};
pub use schema::{init_name_source_fts, sync_name_source_fts_row};

#[cfg(test)]
#[path = "../tests/error_hops.rs"]
mod error_hops;

#[cfg(test)]
#[path = "../tests/hnsw_dispatch.rs"]
mod hnsw_dispatch_tests;

#[cfg(test)]
#[path = "../tests/hnsw_calibration.rs"]
mod hnsw_calibration_tests;
#[cfg(test)]
#[path = "../tests/db.rs"]
mod tests;
