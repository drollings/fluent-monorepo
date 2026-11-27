/// Timeout budget in milliseconds.
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;

pub mod cascade;

pub mod inline_mod {
    pub fn inner() {}
}
