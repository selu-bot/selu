//! What a notification on a phone is made of.
//!
//! Two layers. The outer one is what the relay and the push service can
//! read: the Selu's name, a line that fits any card, a category, a level, a
//! group key that says nothing, and the card's id. The inner one, `enc`, is
//! sealed for the one device ([`super::crypto`]) and holds what the card
//! says and what can be done with it.

use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::notifications::crypto;
use crate::proactive::cards::Card;
use crate::services::digest;

/// The version of what is inside `enc`.
pub const SEALED_VERSION: u32 = 1;

/// The push service takes at most 4096 bytes. Kept a little under, so a
/// relay that writes the same JSON slightly differently still fits.
pub const MAX_PAYLOAD_BYTES: usize = 4000;

/// The six kinds of notification a phone registers, each with the buttons
/// it can show. The ids are the ones the phone registers and reports back.
pub const CATEGORIES: &[(&str, &[&str])] = &[
    (
        "SELU_HEADSUP",
        &["useful", "less_like_this", "snooze", "primary"],
    ),
    ("SELU_APPROVAL", &["allow", "not_now"]),
    ("SELU_DO", &["do_it", "not_now"]),
    ("SELU_QUESTION", &["reply"]),
    ("SELU_BRIEFING", &["open"]),
    ("SELU_DONE", &["undo"]),
];

/// How long "Later" puts a card away.
const SNOOZE_MINUTES: u32 = 60;

/// The category a card's notification is shown as.
pub fn category_for(card_kind: &str) -> &'static str {
    match card_kind {
        "approval" => "SELU_APPROVAL",
        "question" => "SELU_QUESTION",
        "briefing" => "SELU_BRIEFING",
        "done" => "SELU_DONE",
        // heads_up, suggestion and anything newer than this list.
        _ => "SELU_HEADSUP",
    }
}

/// How much a notification may interrupt: quietly for reports of what was
/// done and for briefings, through a Focus only above the critical
/// threshold, and normally otherwise.
pub fn interruption_for(card_kind: &str, critical: bool, quietly: bool) -> &'static str {
    if quietly || matches!(card_kind, "done" | "briefing") {
        "passive"
    } else if critical {
        "time-sensitive"
    } else {
        "active"
    }
}

/// The sound a notification arrives with: the phone's own for one that may
/// interrupt, none for one that is only to be there when the person looks
/// (`passive`: quiet hours, a report of what was done, a briefing, anything
/// the policy wants shown without a sound).
pub fn sound_for(interruption: &str) -> Option<&'static str> {
    matches!(interruption, "active" | "time-sensitive").then_some("default")
}

/// The part of a notification the phone's system reads, the same for a
/// card, word about a conversation and an offered command. The sound is
/// here and nowhere else: the system takes it from `aps`, and the phone
/// leaves it as it arrived when it puts the sealed text in.
fn aps(title: &str, line: &str, category: &str, interruption: &str, thread_key: &str) -> Value {
    let mut aps = json!({
        "alert": { "title": title, "body": line },
        "mutable-content": 1,
        "category": category,
        "interruption-level": interruption,
        "thread-id": thread_key,
    });
    if let Some(sound) = sound_for(interruption) {
        aps["sound"] = json!(sound);
    }
    aps
}

/// The key notifications about one matter are grouped under on the phone.
/// The matter itself (`topic_key`) can be words from the card, so what is
/// sent is a digest only this user's cards share.
pub fn thread_key(user_id: &str, topic_key: &str) -> String {
    let digest = digest::sha256_hex(format!("{user_id}\n{topic_key}").as_bytes());
    format!("t-{}", &digest[..24])
}

/// What a notification says where the push service and the relay can read
/// it: one line that fits any card.
pub fn generic_line(language: &str) -> &'static str {
    if language.starts_with("de") {
        "Etwas Neues für dich"
    } else {
        "Something new for you"
    }
}

/// What each button does, as requests the phone makes to this server when
/// it is pressed: `{ "<button id>": { "method", "path", "body" } }`. Only
/// buttons of the category that this card can answer are listed; a button
/// that is not listed opens the app.
///
/// A card that asks for a yes or no answers through its own two buttons
/// (`allow`, `not_now`). A card that says what was done takes it back
/// through the activity entry that says so (`undo_entry`), when there is
/// exactly one that can be taken back.
fn buttons(category: &str, card: &Card, undo_entry: Option<&str>) -> Map<String, Value> {
    let known = CATEGORIES
        .iter()
        .find(|(name, _)| *name == category)
        .map(|(_, ids)| *ids)
        .unwrap_or_default();
    let card_path = format!("/api/v1/cards/{}", card.id);
    let post = |path: String, body: Value| json!({ "method": "POST", "path": path, "body": body });
    // The first thing on the card the Selu would carry out itself.
    let first_tool = card.actions.as_array().and_then(|actions| {
        actions
            .iter()
            .find(|action| action["kind"] == "tool")
            .map(|action| {
                let mut request = post(
                    format!(
                        "{card_path}/actions/{}",
                        action["id"].as_str().unwrap_or_default()
                    ),
                    json!({}),
                );
                request["label"] = action["label"].clone();
                request
            })
    });
    // The card's own button of one kind, as a request.
    let own = |kind: &str| {
        card.actions.as_array().and_then(|actions| {
            actions
                .iter()
                .find(|action| action["kind"] == kind)
                .map(|action| {
                    let mut request = post(
                        format!(
                            "{card_path}/actions/{}",
                            action["id"].as_str().unwrap_or_default()
                        ),
                        // The answer is written down as given on a notification.
                        json!({ "via": "notification" }),
                    );
                    request["label"] = action["label"].clone();
                    request
                })
        })
    };
    let mut on = Map::new();
    for id in known {
        let request = match *id {
            "useful" | "less_like_this" => Some(post(
                format!("{card_path}/feedback"),
                json!({ "feedback": id }),
            )),
            "snooze" => Some(post(
                format!("{card_path}/state"),
                json!({ "state": "snoozed", "for_minutes": SNOOZE_MINUTES }),
            )),
            // "No" to what the card asks; a card that asks nothing is put away.
            "not_now" => own(crate::services::approvals::ACTION_DENY).or_else(|| {
                Some(post(
                    format!("{card_path}/state"),
                    json!({ "state": "dismissed" }),
                ))
            }),
            // "Yes" to what the card asks, or the first thing it offers.
            "allow" => {
                own(crate::services::approvals::ACTION_APPROVE).or_else(|| first_tool.clone())
            }
            "undo" => undo_entry
                .map(|entry_id| post(format!("/api/v1/activity/{entry_id}/undo"), json!({})))
                .or_else(|| first_tool.clone()),
            "primary" => first_tool.clone(),
            // `reply` is a message to `conversation_id`; `open` opens the
            // app; `do_it` belongs to a command, which is offered by itself
            // (see [`Offer`]).
            _ => None,
        };
        if let Some(request) = request {
            on.insert((*id).to_string(), request);
        }
    }
    on
}

/// Everything one notification is built from.
pub struct Notice<'a> {
    /// Shown in the clear as the notification's title.
    pub selu_name: &'a str,
    pub language: &'a str,
    pub category: &'a str,
    pub interruption: &'a str,
    pub thread_key: &'a str,
    /// The card's title and text, cut to notification length.
    pub title: &'a str,
    pub body: &'a str,
    pub card: &'a Card,
    /// The Selu chat: where a typed reply goes.
    pub conversation_id: &'a str,
    /// How many things wait under "For you" (`cards::count_waiting`).
    pub badge: i64,
    /// The activity entry that takes back what the card says was done.
    pub undo_entry: Option<&'a str>,
}

impl Notice<'_> {
    fn outer(&self, enc: Option<String>) -> Value {
        let mut payload = json!({
            "aps": aps(
                self.selu_name,
                generic_line(self.language),
                self.category,
                self.interruption,
                self.thread_key,
            ),
            "card_id": self.card.id,
            "v": SEALED_VERSION,
        });
        if let Some(enc) = enc {
            payload["enc"] = json!(enc);
        }
        payload
    }

    /// What goes inside `enc`, from everything down to the bare minimum.
    fn sealed_forms(&self) -> Vec<Value> {
        let full = json!({
            "v": SEALED_VERSION,
            "card_id": self.card.id,
            "title": self.title,
            "body": self.body,
            "conversation_id": self.conversation_id,
            "badge": self.badge,
            "on": buttons(self.category, self.card, self.undo_entry),
            "card": self.card,
        });
        // Too big with the whole card: the phone fetches it
        // (`GET /api/v1/cards/{id}`) when it can reach the server, and has
        // the text to show either way.
        let mut without_card = full.clone();
        if let Some(fields) = without_card.as_object_mut() {
            fields.remove("card");
            fields.insert("fetch".to_string(), json!(true));
        }
        // Still too big: the id alone.
        let bare = json!({ "v": SEALED_VERSION, "card_id": self.card.id, "fetch": true });
        vec![full, without_card, bare]
    }
}

/// The notification for one device: the body the push service is given.
/// With no key (`None`) it is the outer layer alone.
pub fn build(notice: &Notice<'_>, key: Option<&[u8; 32]>) -> Result<Value> {
    let Some(key) = key else {
        return Ok(notice.outer(None));
    };
    for sealed in notice.sealed_forms() {
        let enc = crypto::seal(key, &serde_json::to_vec(&sealed)?)?;
        let payload = notice.outer(Some(enc));
        if serde_json::to_vec(&payload)?.len() <= MAX_PAYLOAD_BYTES {
            return Ok(payload);
        }
    }
    Ok(notice.outer(None))
}

/// The category of a notification about a conversation: an answer is
/// there, the Selu asks something, or it could not finish.
pub const CATEGORY_ANSWER: &str = "SELU_ANSWER";

/// What a notification about a conversation tells of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConversationKind {
    /// The Selu has answered what it was asked.
    Answer,
    /// The Selu has stopped to ask for a yes or no and waits.
    Question,
    /// The Selu could not finish.
    Failed,
}

impl ConversationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answer => "answer",
            Self::Question => "question",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "answer" => Some(Self::Answer),
            "question" => Some(Self::Question),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// What a notification about a conversation says where the push service
/// and the relay can read it: that there is an answer, never the answer.
/// It is also all a phone shows that cannot read the rest, or whose owner
/// does not want previews.
pub fn conversation_line(language: &str, kind: ConversationKind) -> &'static str {
    let de = language.starts_with("de");
    match (kind, de) {
        (ConversationKind::Answer, false) => "Your answer is ready",
        (ConversationKind::Answer, true) => "Deine Antwort ist da",
        (ConversationKind::Question, false) => "I need a yes or no from you to go on",
        (ConversationKind::Question, true) => {
            "Ich brauche ein Ja oder Nein von dir, um weiterzumachen"
        }
        (ConversationKind::Failed, false) => "I couldn't finish that. Open the chat to try again.",
        (ConversationKind::Failed, true) => {
            "Das habe ich nicht geschafft. Öffne den Chat und versuch es noch einmal."
        }
    }
}

/// Everything a notification about a conversation is built from.
pub struct ConversationNotice<'a> {
    /// Shown in the clear as the notification's title.
    pub selu_name: &'a str,
    pub language: &'a str,
    pub kind: ConversationKind,
    pub interruption: &'a str,
    /// The conversation a tap opens.
    pub conversation_id: &'a str,
    pub run_id: &'a str,
    /// The beginning of the answer, the question in words, or the line
    /// that says it did not work. Only ever inside `enc`.
    pub body: &'a str,
    /// How many things wait under "For you" (`cards::count_waiting`).
    pub badge: i64,
    /// What notifications of one conversation are grouped under.
    pub thread_key: &'a str,
}

impl ConversationNotice<'_> {
    fn outer(&self, enc: Option<String>) -> Value {
        let mut payload = json!({
            "aps": aps(
                self.selu_name,
                conversation_line(self.language, self.kind),
                CATEGORY_ANSWER,
                self.interruption,
                self.thread_key,
            ),
            // Where a tap leads. Every version of the app opens the
            // conversation named here.
            "thread_id": self.conversation_id,
            "v": SEALED_VERSION,
        });
        if let Some(enc) = enc {
            payload["enc"] = json!(enc);
        }
        payload
    }

    fn sealed(&self, body: &str) -> Value {
        json!({
            "v": SEALED_VERSION,
            "kind": self.kind.as_str(),
            "conversation_id": self.conversation_id,
            "run_id": self.run_id,
            "body": body,
            "badge": self.badge,
        })
    }
}

/// The notification about a conversation for one device. With no key
/// (`None`) it is the outer layer alone: that there is an answer.
pub fn build_conversation(
    notice: &ConversationNotice<'_>,
    key: Option<&[u8; 32]>,
) -> Result<Value> {
    let Some(key) = key else {
        return Ok(notice.outer(None));
    };
    // Shorter and shorter until it fits; in the end the line anyone may read.
    let shorter: String = notice.body.chars().take(80).collect();
    for body in [
        notice.body,
        shorter.as_str(),
        conversation_line(notice.language, notice.kind),
    ] {
        let enc = crypto::seal(key, &serde_json::to_vec(&notice.sealed(body))?)?;
        let payload = notice.outer(Some(enc));
        if serde_json::to_vec(&payload)?.len() <= MAX_PAYLOAD_BYTES {
            return Ok(payload);
        }
    }
    Ok(notice.outer(None))
}

/// The category of a notification that offers something to do.
pub const CATEGORY_DO: &str = "SELU_DO";

/// A command offered to the user: a notification with one button that does
/// it. The outer layer is the same as a card's and says nothing of the
/// command; the command itself is inside `enc`, so a tap can do it on the
/// phone without reaching this server.
pub struct Offer<'a> {
    pub selu_name: &'a str,
    pub language: &'a str,
    pub interruption: &'a str,
    pub thread_key: &'a str,
    pub title: &'a str,
    /// One plain sentence: what a tap will do.
    pub body: &'a str,
    /// The command as a sync hands it over.
    pub command: &'a Value,
    pub conversation_id: &'a str,
    pub badge: i64,
}

impl Offer<'_> {
    fn command_id(&self) -> &Value {
        &self.command["id"]
    }

    fn outer(&self, enc: Option<String>) -> Value {
        let mut payload = json!({
            "aps": aps(
                self.selu_name,
                generic_line(self.language),
                CATEGORY_DO,
                self.interruption,
                self.thread_key,
            ),
            "command_id": self.command_id(),
            "v": SEALED_VERSION,
        });
        if let Some(enc) = enc {
            payload["enc"] = json!(enc);
        }
        payload
    }

    fn sealed_forms(&self) -> Vec<Value> {
        let full = json!({
            "v": SEALED_VERSION,
            "command_id": self.command_id(),
            "title": self.title,
            "body": self.body,
            "conversation_id": self.conversation_id,
            "badge": self.badge,
            // `do_it` is done on the phone, with what is right here; what
            // became of it is reported with the next sync. `not_now` only
            // closes the notification: the command waits for the next sync.
            "on": { "do_it": { "command": self.command } },
        });
        // Too big with the command inside: the phone syncs and is handed it.
        let mut without_command = full.clone();
        if let Some(fields) = without_command.as_object_mut() {
            fields.insert("on".to_string(), json!({}));
            fields.insert("fetch".to_string(), json!(true));
        }
        let bare = json!({ "v": SEALED_VERSION, "command_id": self.command_id(), "fetch": true });
        vec![full, without_command, bare]
    }
}

/// The notification that offers a command to one device. With no key
/// (`None`) it is the outer layer alone: a tap opens the app, which syncs.
pub fn build_offer(offer: &Offer<'_>, key: Option<&[u8; 32]>) -> Result<Value> {
    let Some(key) = key else {
        return Ok(offer.outer(None));
    };
    for sealed in offer.sealed_forms() {
        let enc = crypto::seal(key, &serde_json::to_vec(&sealed)?)?;
        let payload = offer.outer(Some(enc));
        if serde_json::to_vec(&payload)?.len() <= MAX_PAYLOAD_BYTES {
            return Ok(payload);
        }
    }
    Ok(offer.outer(None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(kind: &str, body: &str, actions: Value) -> Card {
        Card {
            id: "card-1".into(),
            kind: kind.into(),
            title: "Two things at 10:30".into(),
            body_md: body.into(),
            why: "Two things at the same time.".into(),
            importance: 80,
            urgency: "now".into(),
            decision: "notify".into(),
            status: "pending".into(),
            actions,
            created_at: "2026-12-17T09:00:00.000Z".into(),
            delivered_at: None,
            seen_at: None,
            feedback: None,
            snoozed_until: None,
            expires_at: None,
            put_away_because: None,
        }
    }

    fn notice<'a>(card: &'a Card, body: &'a str) -> Notice<'a> {
        Notice {
            selu_name: "Mira",
            language: "en",
            category: category_for(&card.kind),
            interruption: "active",
            thread_key: "t-abc",
            title: &card.title,
            body,
            card,
            conversation_id: "thread-main",
            badge: 2,
            undo_entry: None,
        }
    }

    fn opened(payload: &Value, key: &[u8; 32]) -> Value {
        let enc = payload["enc"].as_str().expect("a sealed part");
        serde_json::from_slice(&crypto::open(key, enc).unwrap()).unwrap()
    }

    #[test]
    fn the_outer_layer_says_nothing_of_the_card_and_the_sealed_one_everything() {
        let key = [9u8; 32];
        let card = card(
            "heads_up",
            "Stand-up and the dentist overlap.",
            json!([{ "id": "a1", "kind": "tool", "label": "Move the stand-up" }]),
        );
        let payload = build(
            &notice(&card, "Stand-up and the dentist overlap."),
            Some(&key),
        )
        .unwrap();
        let outer = payload.to_string();
        for text in [
            "Two things",
            "10:30",
            "Stand-up",
            "dentist",
            "Move the",
            "same time",
        ] {
            assert!(!outer.contains(text), "{text} in {outer}");
        }
        assert_eq!(
            payload["aps"],
            json!({
                "alert": { "title": "Mira", "body": "Something new for you" },
                "mutable-content": 1,
                "category": "SELU_HEADSUP",
                "interruption-level": "active",
                "thread-id": "t-abc",
                "sound": "default",
            })
        );
        assert_eq!(payload["card_id"], "card-1");
        assert_eq!(payload["v"], 1);

        let sealed = opened(&payload, &key);
        assert_eq!(sealed["v"], 1);
        assert_eq!(sealed["card_id"], "card-1");
        assert_eq!(sealed["title"], "Two things at 10:30");
        assert_eq!(sealed["body"], "Stand-up and the dentist overlap.");
        assert_eq!(sealed["conversation_id"], "thread-main");
        assert_eq!(sealed["badge"], 2);
        assert_eq!(sealed["card"], serde_json::to_value(&card).unwrap());
        assert!(sealed.get("fetch").is_none());
        assert_eq!(
            sealed["on"],
            json!({
                "useful": { "method": "POST", "path": "/api/v1/cards/card-1/feedback", "body": { "feedback": "useful" } },
                "less_like_this": { "method": "POST", "path": "/api/v1/cards/card-1/feedback", "body": { "feedback": "less_like_this" } },
                "snooze": { "method": "POST", "path": "/api/v1/cards/card-1/state", "body": { "state": "snoozed", "for_minutes": 60 } },
                "primary": { "method": "POST", "path": "/api/v1/cards/card-1/actions/a1", "body": {}, "label": "Move the stand-up" },
            })
        );
    }

    #[test]
    fn each_kind_of_card_gets_its_category_level_and_buttons() {
        assert_eq!(category_for("heads_up"), "SELU_HEADSUP");
        assert_eq!(category_for("suggestion"), "SELU_HEADSUP");
        assert_eq!(category_for("approval"), "SELU_APPROVAL");
        assert_eq!(category_for("question"), "SELU_QUESTION");
        assert_eq!(category_for("briefing"), "SELU_BRIEFING");
        assert_eq!(category_for("done"), "SELU_DONE");
        assert_eq!(category_for("something_new"), "SELU_HEADSUP");
        // Every category a card can get is one of the six.
        for kind in crate::proactive::cards::CARD_KINDS {
            assert!(
                CATEGORIES
                    .iter()
                    .any(|(name, _)| *name == category_for(kind))
            );
        }
        assert_eq!(CATEGORIES.len(), 6);

        assert_eq!(interruption_for("heads_up", false, false), "active");
        assert_eq!(interruption_for("heads_up", true, false), "time-sensitive");
        assert_eq!(interruption_for("heads_up", true, true), "passive");
        assert_eq!(interruption_for("done", true, false), "passive");
        assert_eq!(interruption_for("briefing", false, false), "passive");

        let key = [9u8; 32];
        let on = |kind: &str, actions: Value| {
            let card = card(kind, "Text", actions);
            opened(&build(&notice(&card, "Text"), Some(&key)).unwrap(), &key)["on"].clone()
        };
        let tool = json!([{ "id": "a1", "kind": "reply", "label": "Reply" }, { "id": "a2", "kind": "tool", "label": "Allow it" }]);
        assert_eq!(
            on("approval", tool.clone()),
            json!({
                "allow": { "method": "POST", "path": "/api/v1/cards/card-1/actions/a2", "body": {}, "label": "Allow it" },
                "not_now": { "method": "POST", "path": "/api/v1/cards/card-1/state", "body": { "state": "dismissed" } },
            })
        );
        assert_eq!(
            on("done", tool)["undo"]["path"],
            "/api/v1/cards/card-1/actions/a2"
        );
        // Nothing to carry out: no such button.
        assert_eq!(on("done", json!([])), json!({}));
        assert_eq!(on("question", json!([])), json!({}));
        assert_eq!(on("briefing", json!([])), json!({}));
        assert!(on("heads_up", json!([])).get("primary").is_none());
        // A card that only tells something — a reminder — can be rated and
        // brought back later from its notification. Nothing there puts it
        // aside: that is done on the card itself.
        let telling = on("heads_up", json!([]));
        let mut ids: Vec<&str> = telling
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, ["less_like_this", "snooze", "useful"]);
        assert_eq!(
            telling["snooze"]["body"],
            json!({ "state": "snoozed", "for_minutes": 60 })
        );
        assert!(!telling.to_string().contains("dismissed"));
    }

    #[test]
    fn a_question_is_answered_with_its_own_buttons_and_what_was_done_is_taken_back() {
        let key = [9u8; 32];
        let on = |card: &Card, undo_entry: Option<&'static str>| {
            let mut notice = notice(card, "Text");
            notice.undo_entry = undo_entry;
            opened(&build(&notice, Some(&key)).unwrap(), &key)["on"].clone()
        };
        // The card core makes for what waits for a yes or no.
        let asks = card(
            "approval",
            "Text",
            json!([
                { "id": "a1", "kind": "approve", "label": "Allow" },
                { "id": "a2", "kind": "deny", "label": "Not now" }
            ]),
        );
        assert_eq!(
            on(&asks, None),
            json!({
                "allow": { "method": "POST", "path": "/api/v1/cards/card-1/actions/a1", "body": { "via": "notification" }, "label": "Allow" },
                "not_now": { "method": "POST", "path": "/api/v1/cards/card-1/actions/a2", "body": { "via": "notification" }, "label": "Not now" },
            })
        );
        // What was done is taken back through the entry that says so.
        let did = card("done", "Text", json!([]));
        assert_eq!(
            on(&did, Some("entry-7")),
            json!({ "undo": { "method": "POST", "path": "/api/v1/activity/entry-7/undo", "body": {} } })
        );
        assert_eq!(on(&did, None), json!({}));
    }

    #[test]
    fn what_does_not_fit_is_fetched_and_the_text_still_arrives() {
        let key = [9u8; 32];
        // A long card: the whole of it does not fit beside its own text.
        let long = "A sentence of the card. ".repeat(200);
        let card_long = card("heads_up", &long, json!([]));
        let payload = build(&notice(&card_long, "The short text."), Some(&key)).unwrap();
        assert!(serde_json::to_vec(&payload).unwrap().len() <= MAX_PAYLOAD_BYTES);
        let sealed = opened(&payload, &key);
        assert_eq!(sealed["fetch"], true);
        assert!(sealed.get("card").is_none());
        assert_eq!(sealed["title"], "Two things at 10:30");
        assert_eq!(sealed["body"], "The short text.");
        assert!(sealed["on"].get("useful").is_some());

        // Even the text is too much: the id alone, to be fetched.
        let payload = build(&notice(&card_long, &long), Some(&key)).unwrap();
        assert!(serde_json::to_vec(&payload).unwrap().len() <= MAX_PAYLOAD_BYTES);
        assert_eq!(
            opened(&payload, &key),
            json!({ "v": 1, "card_id": "card-1", "fetch": true })
        );

        // A device without a readable key gets the outer layer alone.
        let payload = build(&notice(&card_long, "The short text."), None).unwrap();
        assert!(payload.get("enc").is_none());
        assert_eq!(payload["card_id"], "card-1");
    }

    #[test]
    fn the_group_key_is_stable_and_says_nothing() {
        let key = thread_key("user-1", "dentist and stand-up");
        assert_eq!(key, thread_key("user-1", "dentist and stand-up"));
        assert_ne!(key, thread_key("user-2", "dentist and stand-up"));
        assert_ne!(key, thread_key("user-1", "something else"));
        assert!(key.starts_with("t-") && key.len() == 26);
        assert!(!key.contains("dentist"));
        assert_eq!(generic_line("de-DE"), "Etwas Neues für dich");
    }

    #[test]
    fn word_about_a_conversation_says_what_only_inside_and_gets_shorter_until_it_fits() {
        let key = [7u8; 32];
        let open = |payload: &Value| -> Value {
            serde_json::from_slice(&crypto::open(&key, payload["enc"].as_str().unwrap()).unwrap())
                .unwrap()
        };
        let notice = |kind, body: &'static str| ConversationNotice {
            selu_name: "Mia",
            language: "de",
            kind,
            interruption: "active",
            conversation_id: "thread-1",
            run_id: "run-1",
            body,
            badge: 3,
            thread_key: "t-abc",
        };
        let answer = notice(
            ConversationKind::Answer,
            "Lissabon ist im Mai am schönsten.",
        );
        let payload = build_conversation(&answer, Some(&key)).unwrap();
        assert_eq!(
            payload["aps"],
            json!({
                "alert": { "title": "Mia", "body": "Deine Antwort ist da" },
                "mutable-content": 1,
                "category": "SELU_ANSWER",
                "interruption-level": "active",
                "thread-id": "t-abc",
                "sound": "default",
            })
        );
        assert_eq!(payload["thread_id"], "thread-1");
        assert!(!payload.to_string().contains("Lissabon"));
        assert_eq!(
            open(&payload),
            json!({
                "v": 1, "kind": "answer", "conversation_id": "thread-1", "run_id": "run-1",
                "body": "Lissabon ist im Mai am schönsten.", "badge": 3,
            })
        );
        // Without a key: that there is an answer, and where a tap leads.
        let bare = build_conversation(&answer, None).unwrap();
        assert!(bare.get("enc").is_none());
        assert_eq!(bare["thread_id"], "thread-1");

        // Too long for one push: its beginning.
        let long: &'static str = Box::leak("ä".repeat(3000).into_boxed_str());
        let payload =
            build_conversation(&notice(ConversationKind::Question, long), Some(&key)).unwrap();
        assert!(serde_json::to_vec(&payload).unwrap().len() <= MAX_PAYLOAD_BYTES);
        let sealed = open(&payload);
        assert_eq!(sealed["kind"], "question");
        assert_eq!(sealed["body"].as_str().unwrap().chars().count(), 80);
        assert_eq!(
            payload["aps"]["alert"]["body"],
            "Ich brauche ein Ja oder Nein von dir, um weiterzumachen"
        );

        for kind in [
            ConversationKind::Answer,
            ConversationKind::Question,
            ConversationKind::Failed,
        ] {
            assert_eq!(ConversationKind::parse(kind.as_str()), Some(kind));
            assert!(!conversation_line("en", kind).is_empty());
        }
        assert_eq!(ConversationKind::parse("card"), None);
    }

    /// Every notification the phone shows as one is built here, and each
    /// rings exactly when it may interrupt.
    #[test]
    fn what_may_interrupt_rings_and_what_is_only_shown_does_not() {
        let key = [9u8; 32];
        let small = card("heads_up", "Text", json!([]));
        let command = json!({ "id": "command-1", "action": "notes.add" });
        // Each of the three, with and without a sealed part.
        let built = |level: &'static str| -> Vec<Value> {
            let mut notice = notice(&small, "Text");
            notice.interruption = level;
            let conversation = ConversationNotice {
                selu_name: "Mira",
                language: "en",
                kind: ConversationKind::Answer,
                interruption: level,
                conversation_id: "thread-1",
                run_id: "run-1",
                body: "Lisbon is at its best in May.",
                badge: 0,
                thread_key: "t-abc",
            };
            let offer = Offer {
                selu_name: "Mira",
                language: "en",
                interruption: level,
                thread_key: "t-abc",
                title: "One tap",
                body: "Adds a note.",
                command: &command,
                conversation_id: "thread-main",
                badge: 0,
            };
            let mut all = Vec::new();
            for key in [Some(&key), None] {
                all.push(build(&notice, key).unwrap());
                all.push(build_conversation(&conversation, key).unwrap());
                all.push(build_offer(&offer, key).unwrap());
            }
            all
        };
        for level in ["active", "time-sensitive"] {
            for payload in built(level) {
                assert_eq!(payload["aps"]["sound"], "default", "{level}: {payload}");
                assert_eq!(payload["aps"]["interruption-level"], level);
            }
        }
        for payload in built("passive") {
            assert!(payload["aps"].get("sound").is_none(), "{payload}");
            assert!(payload["aps"]["alert"].get("sound").is_none());
        }
        // The sound is where the phone's system reads it, not in the part
        // only the app reads.
        for payload in built("active") {
            if payload.get("enc").is_some() {
                assert!(opened(&payload, &key).get("sound").is_none());
            }
        }
        assert_eq!(sound_for("active"), Some("default"));
        assert_eq!(sound_for("time-sensitive"), Some("default"));
        assert_eq!(sound_for("passive"), None);
        assert_eq!(sound_for(""), None);

        // What does not fit still rings: the sound is part of what is counted.
        let long = "A sentence of the card. ".repeat(200);
        let card_long = card("heads_up", &long, json!([]));
        let payload = build(&notice(&card_long, &long), Some(&key)).unwrap();
        assert!(serde_json::to_vec(&payload).unwrap().len() <= MAX_PAYLOAD_BYTES);
        assert_eq!(payload["aps"]["sound"], "default");
    }
}
