use common_core::string::{AnsiStripper, filter_unsafe_chars};

use crate::transforms::{TransformError, TransformStrategy, rewrite_text_messages};
use fluent_types::openai_wire::RouterRequest;

pub struct Sanitize;

impl TransformStrategy for Sanitize {
    fn name(&self) -> &str {
        "sanitize"
    }

    fn transform(&self, request: &RouterRequest) -> Result<RouterRequest, TransformError> {
        rewrite_text_messages(request, |content| {
            let cleaned: String = AnsiStripper::new(content).collect();
            Ok(filter_unsafe_chars(&cleaned))
        })
    }
}
#[cfg(test)]
#[path = "../../tests/transforms_sanitize.rs"]
mod tests;
