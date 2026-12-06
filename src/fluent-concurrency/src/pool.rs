//! Bounded async queue, worker pool, and concurrency limiter.
//!
//! Compatibility facade: the public pool types live in the leaf modules
//! below and are re-exported here, so every existing
//! `fluent_concurrency::pool::X` path keeps resolving byte-identically.
//! Both async close-aware queues live here: `pool::Queue` (FIFO) and
//! `pool::PriorityQueue` (priority-ordered shell over the same core).
//! New code may import the leaf path (for example
//! `fluent_concurrency::pool::queue::Queue`) directly.
//!
//! Cost contract: fire-and-forget submits allocate nothing per job;
//! result pools allocate one `oneshot` per submit (`submit_all`
//! pre-sizes its output vec exactly). Queues never hold a lock across
//! `.await`; pool sizing (cap/queue_capacity) is caller-owned tuning.
//!
//! Construction contract: every bounded constructor has a fallible
//! `try_new` (and `try_with_queue_capacity` where a queue bound is
//! explicit) returning `Err(CapacityError)` on zero; `new` is the
//! infallible convenience for literal non-zero capacities and panics
//! with the same reason. Pick `try_*` whenever a bound comes from
//! configuration or arithmetic.

mod common;
pub mod limiter;
pub mod priority;
pub mod queue;
pub mod result;
pub mod traits;
pub mod worker;

pub use self::limiter::Limiter;
pub use self::priority::PriorityResultPool;
pub use self::queue::Queue;
pub use self::result::{ResultPool, ResultPoolError, map_pool_error};
pub use self::traits::{CapacityError, PoolError, PriorityRequestPool, RequestPool, SinkPool};
pub use self::worker::WorkerPool;
pub use crate::queue::PriorityQueue;

#[cfg(test)]
#[path = "../tests/pool.rs"]
mod tests;
