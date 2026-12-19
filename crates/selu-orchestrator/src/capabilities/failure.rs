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
    /// The container itself could not be reached, or the connection to it
    /// broke: as the transport reported it, never read out of a text.
    pub container_lost: bool,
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
        container_lost: false,
        inner: error,
    })
}

/// As [`at`], for a failure of the transport itself: the container did not
/// answer at all, or the connection to it broke.
pub fn container_lost(stage: CallStage, error: anyhow::Error) -> anyhow::Error {
    if error.downcast_ref::<CallFailure>().is_some() {
        return error;
    }
    anyhow::Error::new(CallFailure {
        stage,
        container_lost: true,
        inner: error,
    })
}

/// Whether a call failed because its container could not be reached. An
/// error the tool itself answered with never counts, whatever it says.
pub fn is_container_lost(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<CallFailure>()
        .is_some_and(|failure| failure.container_lost)
}

/// Whether a status says the connection failed rather than the tool: the
/// container could not be connected to (`Unavailable`), or the connection
/// broke under the call — which the transport reports as `Unknown` with
/// the error it ran into, where a status the other side sent has none.
pub fn connection_failed(status: &tonic::Status) -> bool {
    use std::error::Error;
    match status.code() {
        tonic::Code::Unavailable => true,
        tonic::Code::Unknown => status.source().is_some(),
        _ => false,
    }
}

/// The same for a call that had only just been connected for: only a
/// connection that broke counts, since `Unavailable` is then the other
/// side declining.
pub fn connection_broke(status: &tonic::Status) -> bool {
    use std::error::Error;
    status.code() == tonic::Code::Unknown && status.source().is_some()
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

    #[test]
    fn only_the_transport_can_say_that_a_container_is_lost_never_a_tools_words() {
        // Whatever a tool writes in its error, it answered: it is there.
        for said in [
            "not connected",
            "connection lost",
            "transport error",
            "connect",
        ] {
            let tool = at(
                CallStage::ToolError,
                anyhow::anyhow!("the tool said: {said}"),
            );
            assert!(!is_container_lost(&tool), "{said}");
            assert!(!is_container_lost(&anyhow::anyhow!("{said}")), "{said}");
            // And a status the other side sent with those words is no lost connection.
            assert!(!connection_failed(&tonic::Status::internal(said)), "{said}");
            assert!(!connection_failed(&tonic::Status::unknown(said)), "{said}");
            assert!(
                !connection_broke(&tonic::Status::unavailable(said)),
                "{said}"
            );
        }
        // Nothing listening is a lost container; so is a connection that broke.
        assert!(connection_failed(&tonic::Status::unavailable(
            "tcp connect error"
        )));
        let broke = tonic::Status::from_error("connection reset".into());
        assert_eq!(broke.code(), tonic::Code::Unknown);
        assert!(connection_failed(&broke) && connection_broke(&broke));
        let lost = container_lost(
            CallStage::Transport(tonic::Code::Unavailable),
            anyhow::anyhow!("gone"),
        );
        assert!(is_container_lost(&lost));
        assert_eq!(lost.to_string(), "gone");
    }
}
