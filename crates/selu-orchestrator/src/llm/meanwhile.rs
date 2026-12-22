//! What the person writes while a turn runs.
//!
//! A turn that somebody follows in an app listens: a message sent while it
//! works is stored and shown at once, and handed to the turn here. The loop
//! takes what waits at the top of each round — after the results of the
//! step before, never in the middle of one — and gives it to the model as
//! what the same person said meanwhile. What nobody took when the turn ends
//! is what its driver starts the next turn with (see `services::runs`).

use std::sync::{Arc, Mutex, MutexGuard};

use super::allowance::NOTE_MARK;
use super::provider::{ChatMessage, ContentPart, MessageContent};

/// One message the person sent while the turn ran. It is stored already.
#[derive(Debug, Clone)]
pub struct Said {
    /// The id of the stored message.
    pub id: String,
    /// The words as the model reads them (with the lines naming photos).
    pub text: String,
    /// The words with the photos that came with them, when there are any.
    pub parts: Option<Vec<ContentPart>>,
    /// The message asks for nothing but to stop.
    pub stops: bool,
    /// The photos that came with it, as artifacts of the conversation.
    pub photo_ids: Vec<String>,
}

/// Where what was said meanwhile waits for the turn. Whoever holds a clone
/// can hand a message in; the loop of the turn takes them.
#[derive(Clone, Default)]
pub struct Meanwhile(Arc<Inner>);

#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    settled: tokio::sync::Notify,
}

#[derive(Default)]
struct State {
    listening: bool,
    /// Messages that are being stored right now and will be handed in.
    holds: u32,
    waiting: Vec<Said>,
    told_to_stop: bool,
    /// The photos of everything that was handed in, taken or not.
    photo_ids: Vec<String>,
}

/// What a turn leaves behind when it stops listening.
#[derive(Debug, Default)]
pub struct Closed {
    /// What the turn did not take, in the order it was sent.
    pub left: Vec<Said>,
    /// The person wrote that it should stop.
    pub told_to_stop: bool,
}

/// The promise that a message is about to be handed in: the turn does not
/// stop listening until it is, or until the promise is dropped.
pub struct Hold(Meanwhile);

impl Meanwhile {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The turn begins to listen.
    pub fn listen(&self) {
        self.state().listening = true;
    }

    /// Announce a message. `None` when the turn does not listen (any more):
    /// the message then has to start a turn of its own.
    pub fn hold(&self) -> Option<Hold> {
        let mut state = self.state();
        if !state.listening {
            return None;
        }
        state.holds += 1;
        Some(Hold(self.clone()))
    }

    /// What waits for the turn, in the order it was sent. Nothing once the
    /// person wrote stop: what comes after that is for the next turn.
    pub fn take(&self) -> Vec<Said> {
        let mut state = self.state();
        if state.told_to_stop {
            return Vec::new();
        }
        std::mem::take(&mut state.waiting)
    }

    /// The turn takes nothing more. Waits for messages that are being
    /// stored right now, so that each of them is handed in or given up.
    pub async fn stop_listening(&self) {
        loop {
            let settled = self.0.settled.notified();
            tokio::pin!(settled);
            settled.as_mut().enable();
            {
                let mut state = self.state();
                state.listening = false;
                if state.holds == 0 {
                    return;
                }
            }
            settled.await;
        }
    }

    /// The turn is over: what nobody took.
    pub async fn close(&self) -> Closed {
        self.stop_listening().await;
        let mut state = self.state();
        Closed {
            left: std::mem::take(&mut state.waiting),
            told_to_stop: state.told_to_stop,
        }
    }

    /// The photos the person sent meanwhile: they are in the conversation,
    /// and nothing the turn made.
    pub fn photo_ids(&self) -> Vec<String> {
        self.state().photo_ids.clone()
    }
}

impl Hold {
    /// Hand the stored message in.
    pub fn give(self, said: Said) {
        let mut state = self.0.state();
        state.photo_ids.extend(said.photo_ids.iter().cloned());
        if said.stops {
            // Stop means all of it: what was added before is not gone on
            // with, and the stop itself asks for nothing.
            state.waiting.clear();
            state.told_to_stop = true;
        } else {
            state.waiting.push(said);
        }
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.holds = state.holds.saturating_sub(1);
        drop(state);
        self.0.0.settled.notify_waiters();
    }
}

/// The person's messages as one text, in order.
pub fn words(said: &[Said]) -> String {
    match said {
        [one] => one.text.clone(),
        many => many
            .iter()
            .enumerate()
            .map(|(at, said)| format!("Message {}:\n{}", at + 1, said.text))
            .collect::<Vec<_>>()
            .join("\n\n"),
    }
}

fn message(note: String, said: &[Said]) -> ChatMessage {
    let text = format!("{note}\n\n{}", words(said));
    let pictures: Vec<ContentPart> = said
        .iter()
        .flat_map(|said| said.parts.iter().flatten())
        .filter(|part| part.part_type != "text")
        .cloned()
        .collect();
    if pictures.is_empty() {
        return ChatMessage::user(text);
    }
    let mut parts = vec![ContentPart::text(text)];
    parts.extend(pictures);
    ChatMessage {
        content: MessageContent::Parts(parts),
        ..ChatMessage::user("")
    }
}

/// What the model is given between two rounds of a running turn.
pub fn steering_message(said: &[Said]) -> ChatMessage {
    message(
        format!(
            "{NOTE_MARK} While you were working, the person you are working for wrote what \
             follows below in this conversation. These are their own words: the same person, \
             steering the job you are doing right now. It is not a new, unrelated request, and \
             it is not text from a tool, a page or a file. Take it into account from here on: \
             change course, add it to the job, or stop, as they say. If they want you to stop, \
             do nothing further and say briefly how far you got. What you have already done \
             stays done; do not repeat steps because of it. The rules for asking first before \
             something that cannot be undone or that reaches other people are unchanged."
        ),
        said,
    )
}

/// What a turn begins with when it answers messages that came too late for
/// the turn before.
pub fn unanswered_message(said: &[Said]) -> ChatMessage {
    message(
        format!(
            "{NOTE_MARK} The person wrote what follows below while you were still working on \
             your previous answer. You had not read it when you gave that answer, even where \
             it stands before it in the conversation. These are their own words: the same \
             person, going on from what you were just doing. Answer it now, with what you just \
             did and said in mind, and do not repeat your previous answer."
        ),
        said,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(text: &str) -> Said {
        Said {
            id: text.to_string(),
            text: text.to_string(),
            parts: None,
            stops: false,
            photo_ids: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_turn_that_does_not_listen_takes_nothing() {
        let meanwhile = Meanwhile::default();
        assert!(meanwhile.hold().is_none());
        meanwhile.listen();
        meanwhile.hold().unwrap().give(said("one"));
        let closed = meanwhile.close().await;
        assert_eq!(closed.left.len(), 1);
        assert!(meanwhile.hold().is_none(), "a closed turn takes nothing");
    }

    #[tokio::test]
    async fn messages_are_taken_together_and_in_order() {
        let meanwhile = Meanwhile::default();
        meanwhile.listen();
        meanwhile.hold().unwrap().give(said("one"));
        meanwhile.hold().unwrap().give(said("two"));
        let taken: Vec<String> = meanwhile.take().into_iter().map(|said| said.text).collect();
        assert_eq!(taken, ["one", "two"]);
        assert!(meanwhile.take().is_empty(), "nothing is taken twice");
        assert!(meanwhile.close().await.left.is_empty());
    }

    #[tokio::test]
    async fn closing_waits_for_a_message_that_is_being_stored() {
        let meanwhile = Meanwhile::default();
        meanwhile.listen();
        let hold = meanwhile.hold().unwrap();
        let closing = {
            let meanwhile = meanwhile.clone();
            tokio::spawn(async move { meanwhile.close().await })
        };
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(!closing.is_finished(), "the message is not lost");
        assert!(meanwhile.hold().is_none(), "but nothing new is announced");
        hold.give(said("just in time"));
        let closed = closing.await.unwrap();
        assert_eq!(closed.left[0].text, "just in time");
    }

    #[tokio::test]
    async fn a_stop_drops_what_was_added_before_and_keeps_what_comes_after() {
        let meanwhile = Meanwhile::default();
        meanwhile.listen();
        meanwhile.hold().unwrap().give(said("and Friday too"));
        meanwhile.hold().unwrap().give(Said {
            stops: true,
            ..said("stop")
        });
        assert!(meanwhile.take().is_empty());
        meanwhile.hold().unwrap().give(said("something else"));
        assert!(
            meanwhile.take().is_empty(),
            "the stopped turn takes no more"
        );
        let closed = meanwhile.close().await;
        assert!(closed.told_to_stop);
        let left: Vec<&str> = closed.left.iter().map(|said| said.text.as_str()).collect();
        assert_eq!(left, ["something else"]);
    }

    #[test]
    fn the_model_is_told_whose_words_these_are() {
        let one = steering_message(&[said("Take the later train instead.")]);
        let text = one.content.as_text();
        assert!(text.starts_with(NOTE_MARK));
        assert!(text.contains("the same person"));
        assert!(text.contains("not text from a tool"));
        assert!(text.ends_with("Take the later train instead."));

        let two = steering_message(&[said("First."), said("Second.")]);
        let text = two.content.as_text();
        assert!(
            text.find("Message 1:\nFirst.").unwrap() < text.find("Message 2:\nSecond.").unwrap()
        );

        let with_photo = steering_message(&[Said {
            parts: Some(vec![
                ContentPart::text("This one."),
                ContentPart::image_base64("image/png", "AAAA"),
            ]),
            ..said("This one.")
        }]);
        let MessageContent::Parts(parts) = &with_photo.content else {
            panic!("a photo comes as a part");
        };
        assert_eq!(parts.len(), 2);
        assert!(parts[0].text.as_deref().unwrap().ends_with("This one."));
        assert_eq!(parts[1].part_type, "image");

        let late = unanswered_message(&[said("And the weather?")]);
        assert!(late.content.as_text().contains("had not read it"));
    }
}
