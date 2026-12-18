//! Where a tool call stopped, for callers that have to tell the cases apart
//! without reading the error's text.
//!
//! The text of a failed call may quote what the tool or the outside world
//! said. Whoever records why something failed keeps the stage — a fixed set
//! of values core knows by itself — and never the text.

use std::fmt;

/// The point at which a tool call failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallStage {
    /// The skill's container could not be started or reached to begin with.
    Start,
    /// A shared container had no free slot in time.
    Busy,
    /// The call did not get through or did not come back: the status the
    /// transport itself reported.
    Transport(tonic::Code),
    /// The tool ran and answered with an error.
    ToolError,
    /// The tool answered with something that is not text.
    NotText,
}

/// An error of a tool call with the stage it failed at. It reads exactly
/// like the error it wraps.
#[derive(Debug)]
pub struct CallFailure {
    pub stage: CallStage,
    inner: anyhow::Error,
}

impl fmt::Display for CallFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.inner, f)
    }
}

impl std::error::Error for CallFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.inner.source()
    }
}

/// Mark an error with the stage it happened at.
pub fn at(stage: CallStage, error: anyhow::Error) -> anyhow::Error {
    // Marked once: the first, most specific stage stays.
    if error.downcast_ref::<CallFailure>().is_some() {
        return error;
    }
    anyhow::Error::new(CallFailure {
        stage,
        inner: error,
    })
}

/// The stage an error was marked with, if any.
pub fn stage_of(error: &anyhow::Error) -> Option<CallStage> {
    error.downcast_ref::<CallFailure>().map(|f| f.stage)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marked_error_reads_like_the_one_it_wraps_and_keeps_its_first_stage() {
        let plain = anyhow::anyhow!("the tool said something private");
        assert_eq!(stage_of(&plain), None);
        let marked = at(CallStage::ToolError, plain);
        assert_eq!(marked.to_string(), "the tool said something private");
        assert_eq!(stage_of(&marked), Some(CallStage::ToolError));
        let again = at(CallStage::Start, marked);
        assert_eq!(stage_of(&again), Some(CallStage::ToolError));
    }
}
