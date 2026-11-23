use crate::WorkError;

/// Fail-closed self-consistency check shared by supervision (`execute`)
/// and the decision path. Implementors keep their existing error type.
pub trait WvrValidate {
    type Err: core::fmt::Display;
    fn validate(&self) -> Result<(), Self::Err>;
}

/// Bridge a [`WvrValidate`] impl into supervision `execute`: invalid config
/// becomes [`WorkError::Execution`] with the caller's context prefix.
pub fn check_for_execute<T: WvrValidate>(value: &T, context: &str) -> Result<(), WorkError> {
    value
        .validate()
        .map_err(|e| WorkError::execution_context(context, e))?;
    Ok(())
}

#[cfg(test)]
#[path = "../tests/validate.rs"]
mod tests;
