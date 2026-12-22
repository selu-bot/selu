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
    /// What the tool itself answered when it failed. Kept beside the error
    /// and never in its text, so that nothing that logs or records the
    /// error carries it along.
    said: Option<Said>,
    inner: anyhow::Error,
}

/// What a tool that failed answered: its own words about what went wrong,
/// and whatever else it sent along (a page as it stood, a partial result).
/// Both are content from outside.
#[derive(Clone, PartialEq, Eq)]
pub struct Said {
    /// The tool's own error text. A value that is not text is given as JSON.
    pub error: String,
    /// The other fields of the answer, as a JSON object in text. `None`
    /// when the tool sent nothing but the error.
    pub data: Option<String>,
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

/// Printed for debugging by its size alone: the words are not for a log.
impl fmt::Debug for Said {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Said")
            .field("error_chars", &self.error.chars().count())
            .field("data_bytes", &self.data.as_ref().map(String::len))
            .finish()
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
        said: None,
        inner: error,
    })
}

/// A tool that ran and answered with an error: the stage is
/// [`CallStage::ToolError`], and what it answered travels with the error
/// for the one reader it is meant for — the model that made the call (see
/// `agents::failed_call`). The error's own text stays `error`'s.
pub fn tool_said(error: anyhow::Error, said: Said) -> anyhow::Error {
    if error.downcast_ref::<CallFailure>().is_some() {
        return error;
    }
    anyhow::Error::new(CallFailure {
        stage: CallStage::ToolError,
        container_lost: false,
        said: Some(said),
        inner: error,
    })
}

/// What the tool answered when it failed, if the error is one of a tool
/// that answered.
pub fn said_of(error: &anyhow::Error) -> Option<&Said> {
    error
        .downcast_ref::<CallFailure>()
        .and_then(|failure| failure.said.as_ref())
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
        said: None,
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
    fn what_a_failed_tool_answered_travels_beside_the_error_and_not_in_its_text() {
        let failed = tool_said(
            anyhow::anyhow!("the tool reported an error"),
            Said {
                error: "no such page: private".to_string(),
                data: Some(r#"{"snapshot":"a private page"}"#.to_string()),
            },
        );
        assert_eq!(stage_of(&failed), Some(CallStage::ToolError));
        assert!(!is_container_lost(&failed));
        assert_eq!(failed.to_string(), "the tool reported an error");
        for printed in [
            format!("{failed:#}"),
            format!("{failed:?}"),
            format!("{failed:#?}"),
        ] {
            assert!(!printed.contains("private"), "{printed}");
        }
        let said = said_of(&failed).expect("what it said");
        assert_eq!(said.error, "no such page: private");
        // Any other failure carries nothing of the kind.
        assert!(said_of(&at(CallStage::Start, anyhow::anyhow!("no"))).is_none());
        assert!(said_of(&anyhow::anyhow!("no")).is_none());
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
