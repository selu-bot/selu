//! Try the voice service that is chosen: open a connection the way a
//! conversation would, wait a moment for the service to object, and close
//! it. Nothing is said and nothing of anybody's is sent — no instructions
//! of a Selu, no tools, no history, no sound.
//!
//! This is what tells an administrator why a voice does not work, without
//! reading logs: the key, the permission, the model, or the way there.

use std::time::Duration;

use super::link::{self, Down, Refusal, Setup, Up};
use super::settings::{self, Kind};

/// What trying the voice service came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Checked {
    Works,
    /// No voice service is chosen.
    NothingChosen,
    Refused(Refusal),
}

pub async fn check(state: &crate::state::AppState) -> anyhow::Result<Checked> {
    let settings = settings::load(&state.db).await?;
    if settings.kind == Kind::Off {
        return Ok(Checked::NothingChosen);
    }
    if !settings::ready_for_voice(&state.db, &settings).await? {
        return Ok(Checked::Refused(Refusal::Credentials));
    }
    let setup = Setup {
        kind: settings.kind,
        model_id: settings.model_id.clone(),
        voice: settings.voice.clone(),
        language: "en".to_string(),
        instructions: "This is a connection check. Say nothing and wait.".to_string(),
        history: Vec::new(),
        tools: Vec::new(),
        safety_identifier: "selu-voice-check".to_string(),
    };
    let mut link = match link::connect(state, &settings.provider_id, setup).await {
        Ok(link) => link,
        Err(error) => return Ok(Checked::Refused(link::refusal_of(&error))),
    };
    let objection = |down: &Down| match down {
        Down::Closed { reason } => Some(Refusal::from_reason(reason).unwrap_or(Refusal::Other)),
        Down::Trouble { code } => Some(Refusal::from_answer(0, code, "")),
        _ => None,
    };
    // First the service has to say the session is set up …
    let mut refused = None;
    let ready = tokio::time::timeout(Duration::from_secs(10), async {
        while let Some(down) = link.down.recv().await {
            if let Some(why) = objection(&down) {
                refused = Some(why);
                return false;
            }
            if matches!(down, Down::Ready { .. }) {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    // … then it is given a moment to object to what it was opened with.
    if ready {
        let _ = tokio::time::timeout(state.voice.timing().check_wait, async {
            while let Some(down) = link.down.recv().await {
                if let Some(why) = objection(&down) {
                    refused = Some(why);
                    return;
                }
            }
        })
        .await;
    } else if refused.is_none() {
        refused = Some(Refusal::Unreachable);
    }
    let _ = link.up.send(Up::Close).await;
    state.voice.note_problem(refused);
    Ok(match refused {
        Some(why) => Checked::Refused(why),
        None => Checked::Works,
    })
}
