//! One notification when the Selu has answered.
//!
//! Somebody asks their Selu something and puts the phone away. Nothing is
//! shown on the Lock Screen while it works; when it is done the phone gets
//! one ordinary notification, and a tap opens the conversation. The same
//! goes for the two other ways such a run can need its person: it stops to
//! ask for a yes or no (`question`), or it could not finish (`failed`).
//!
//! It is only sent when nobody is looking at that conversation. An app or
//! a browser that has the conversation on screen says so the moment the
//! answer reaches it (`POST /api/v1/conversations/{id}/seen`); the server
//! waits a few seconds for that word before it sends anything. The app
//! holds back the banner as well when it is in front on that conversation.
//!
//! Like everything for a phone it goes through the outbox, so there is one
//! sender, one retry rule and one place where a dead token is noticed. What
//! the answer says is sealed for the one phone: the relay and the push
//! service see the Selu's name and that there is an answer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Timelike;
use serde_json::json;
use tracing::warn;

use crate::devices::registry as devices;
use crate::notifications::outbox::{self, Attempt, CHANNEL_APNS_CONVERSATION, Queued};
use crate::notifications::payload::{self, ConversationKind, ConversationNotice};
use crate::notifications::relay::{Legacy, Protocol, Push, PushType, SignedPush};
use crate::proactive::delivery::Policy;
use crate::state::AppState;

/// How long the server waits for an app or a browser to say that the
/// conversation is on screen before it notifies the phones.
pub const GRACE: Duration = Duration::from_secs(3);
/// A conversation somebody looked at this long ago says nothing about now.
const FORGET_AFTER: Duration = Duration::from_secs(600);

/// Which conversations are on somebody's screen right now, as their apps
/// and browsers say. Kept in memory: it is only ever about the last few
/// seconds.
#[derive(Clone)]
pub struct Looking {
    seen: Arc<Mutex<HashMap<(String, String), Instant>>>,
    /// See [`GRACE`]. Tests do not wait.
    pub grace: Duration,
}

impl Default for Looking {
    fn default() -> Self {
        Self {
            seen: Arc::default(),
            grace: GRACE,
        }
    }
}

impl Looking {
    /// The conversation is on a screen its owner is looking at.
    pub fn note(&self, user_id: &str, conversation_id: &str) {
        let now = Instant::now();
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        seen.retain(|_, at| now.duration_since(*at) < FORGET_AFTER);
        seen.insert((user_id.to_string(), conversation_id.to_string()), now);
    }

    /// Whether somebody looked at the conversation at `since` or later.
    pub fn since(&self, user_id: &str, conversation_id: &str, since: Instant) -> bool {
        self.seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(user_id.to_string(), conversation_id.to_string()))
            .is_some_and(|at| *at >= since)
    }
}

/// Something a conversation has for its person.
#[derive(Debug, Clone)]
pub struct Word {
    pub user_id: String,
    pub pipe_id: String,
    pub conversation_id: String,
    pub run_id: String,
    pub kind: ConversationKind,
    /// The question that waits, for [`ConversationKind::Question`].
    pub approval_id: Option<String>,
    /// The answer, or the question in words. Not used for `Failed`.
    pub text: String,
    /// The moment just before the conversation's own event went out: who
    /// has seen the conversation since has seen this.
    pub since: Instant,
}

/// A run somebody follows is over: tell the phones, unless somebody is
/// looking. `answer` is what the Selu said, `None` when it could not finish.
pub fn run_ended(
    state: &AppState,
    user_id: &str,
    pipe_id: &str,
    conversation_id: &str,
    run_id: &str,
    answer: Option<&str>,
    since: Instant,
) {
    say_unless_seen(
        state,
        Word {
            user_id: user_id.to_string(),
            pipe_id: pipe_id.to_string(),
            conversation_id: conversation_id.to_string(),
            run_id: run_id.to_string(),
            kind: match answer {
                Some(_) => ConversationKind::Answer,
                None => ConversationKind::Failed,
            },
            approval_id: None,
            text: answer.unwrap_or_default().to_string(),
            since,
        },
    );
}

/// Wait for word that the conversation is on a screen, then tell the
/// phones if none came. Never holds up the run.
pub fn say_unless_seen(state: &AppState, word: Word) {
    let state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(state.looking.grace).await;
        if let Err(e) = say(&state, &word).await {
            warn!(run_id = %word.run_id, "Could not queue the notification about a conversation: {e:#}");
        }
    });
}

/// Queue the notification, one row per phone that may be notified. Returns
/// how many were written; none when somebody is looking, when phones are
/// not to be notified, or when it is no longer true.
pub(crate) async fn say(state: &AppState, word: &Word) -> Result<usize> {
    let db = &state.db;
    if state
        .looking
        .since(&word.user_id, &word.conversation_id, word.since)
        || !crate::notifications::settings::push_enabled(db).await
    {
        return Ok(0);
    }
    match word.kind {
        // Answered while the server waited: nothing is asked any more.
        ConversationKind::Question => {
            if !still_asked(state, word.approval_id.as_deref(), &word.user_id).await? {
                return Ok(0);
            }
        }
        // A run that left its questions on a card is announced by that
        // card, which has a notification of its own: never two.
        ConversationKind::Answer | ConversationKind::Failed => {
            let asks_on_a_card = sqlx::query_scalar!(
                r#"SELECT COUNT(*) as "n!: i64" FROM cards
                   WHERE user_id = ? AND run_id = ? AND kind = 'approval'
                     AND status IN ('pending', 'delivered', 'seen', 'opened')"#,
                word.user_id,
                word.run_id
            )
            .fetch_one(db)
            .await?;
            if asks_on_a_card > 0 {
                return Ok(0);
            }
        }
    }
    // The person's quiet hours: it is there when they look, without a sound.
    let persona = crate::persona::load_or_default(db, &word.user_id).await;
    let tz = crate::proactive::user_time_zone(db, &word.user_id).await;
    let local = state.proactive.now().with_timezone(&tz).time();
    let quiet = Policy::for_persona(&persona).in_quiet_hours(local.hour() * 60 + local.minute());
    // The relay as it runs today rings for everything it forwards.
    if quiet && state.push_relay.protocol() != Protocol::V2 {
        return Ok(0);
    }
    let language = crate::i18n::user_language(db, &word.user_id).await;
    let body = match word.kind {
        ConversationKind::Failed => String::new(),
        _ => outbox::shorten(&plain(&word.text), outbox::MAX_BODY_CHARS),
    };
    let body = if body.is_empty() {
        payload::conversation_line(&language, word.kind).to_string()
    } else {
        body
    };
    let details = json!({
        "kind": word.kind.as_str(),
        "conversation_id": word.conversation_id,
        "run_id": word.run_id,
        "approval_id": word.approval_id,
        "pipe_id": word.pipe_id,
        "body": body,
        "interruption": if quiet { "passive" } else { "active" },
    });
    // A retry never doubles: rows of one moment share its id.
    let collapse_id = word.approval_id.as_deref().unwrap_or(&word.run_id);
    let phones = devices::push_targets(db, &word.user_id).await?;
    for phone in &phones {
        outbox::enqueue_other(
            state,
            &outbox::Other {
                user_id: &word.user_id,
                device_id: Some(&phone.device_id),
                channel: CHANNEL_APNS_CONVERSATION,
                pipe_id: Some(&word.pipe_id),
                collapse_id,
                details: &details,
            },
        )
        .await?;
    }
    if !phones.is_empty() {
        outbox::send_soon(state);
    }
    Ok(phones.len())
}

async fn still_asked(state: &AppState, approval_id: Option<&str>, user_id: &str) -> Result<bool> {
    let Some(approval_id) = approval_id else {
        return Ok(false);
    };
    Ok(
        crate::permissions::approvals::get(&state.db, user_id, approval_id)
            .await?
            .is_some_and(|approval| approval.is_pending()),
    )
}

/// What the Selu wrote, as a notification can show it: without the marks
/// that only mean something where text is laid out, on one line.
pub fn plain(markdown: &str) -> String {
    let mut out = String::with_capacity(markdown.len());
    for line in markdown.lines() {
        let line = line.trim();
        // Headings, quotes and rules are marks at the start of a line.
        let line = line.trim_start_matches(['#', '>']).trim_start();
        if line.is_empty()
            || line
                .chars()
                .all(|c| matches!(c, '-' | '*' | '_' | '=' | '`'))
        {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(line);
    }
    // `[words](address)` reads as its words.
    let mut text = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        match after.find("](").and_then(|close| {
            after[close + 2..]
                .find(')')
                .map(|end| (close, close + 2 + end))
        }) {
            Some((close, end)) if !after[..close].contains('[') => {
                text.push_str(&rest[..open]);
                text.push_str(&after[..close]);
                rest = &after[end + 1..];
            }
            _ => {
                text.push_str(&rest[..=open]);
                rest = after;
            }
        }
    }
    text.push_str(rest);
    text.replace("**", "")
        .replace("__", "")
        .replace('`', "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) async fn send(state: &AppState, queued: &Queued) -> Attempt {
    let Some(details) = queued.details(state) else {
        return Attempt::GiveUp("outbox.unreadable_payload");
    };
    let text = |key: &str| details[key].as_str().unwrap_or_default().to_string();
    let (Some(device_id), Some(kind)) = (&queued.device_id, ConversationKind::parse(&text("kind")))
    else {
        return Attempt::GiveUp("outbox.incomplete");
    };
    // Answered while the row waited: the question is not asked any more.
    if kind == ConversationKind::Question {
        match still_asked(state, details["approval_id"].as_str(), &queued.user_id).await {
            Ok(true) => {}
            Ok(false) => return Attempt::GiveUp("approval.no_longer_open"),
            Err(_) => return Attempt::Retry("outbox.storage"),
        }
    }
    let target = match devices::push_targets(&state.db, &queued.user_id).await {
        Ok(targets) => targets
            .into_iter()
            .find(|target| &target.device_id == device_id),
        Err(_) => return Attempt::Retry("outbox.storage"),
    };
    let Some(target) = target else {
        return Attempt::GiveUp("device.cannot_be_notified");
    };
    let selu_name = crate::persona::load_or_default(&state.db, &queued.user_id)
        .await
        .name;
    let (conversation_id, body) = (text("conversation_id"), text("body"));
    let push = match state.push_relay.protocol() {
        // The relay as it runs today builds the notification itself and
        // has to be told what it says, as it is for a card.
        Protocol::V1 => {
            let instance_id = match crate::persistence::db::get_instance_id(&state.db).await {
                Ok(id) => id,
                Err(_) => return Attempt::Retry("outbox.storage"),
            };
            Push::V1(Legacy::Conversation {
                instance_id,
                device_token: target.push_token.clone(),
                pipe_id: text("pipe_id"),
                conversation_id,
                title: selu_name,
                body,
            })
        }
        Protocol::V2 => {
            let language = crate::i18n::user_language(&state.db, &queued.user_id).await;
            let Ok(badge) = crate::proactive::cards::count_waiting(
                &state.db,
                &queued.user_id,
                state.proactive.now(),
            )
            .await
            else {
                return Attempt::Retry("outbox.storage");
            };
            // A phone whose key cannot be read still hears that there is
            // an answer, in the words anyone may read.
            let key =
                crate::notifications::crypto::device_key(&state.db, &state.credentials, device_id)
                    .await
                    .inspect_err(|e| warn!(device_id, "Sending without the sealed part: {e:#}"))
                    .ok();
            let interruption = match details["interruption"].as_str() {
                Some("passive") => "passive",
                _ => "active",
            };
            // Grouped by conversation, under a key that says nothing.
            let thread_key =
                payload::thread_key(&queued.user_id, &format!("conversation\n{conversation_id}"));
            let notice = ConversationNotice {
                selu_name: &selu_name,
                language: &language,
                kind,
                interruption,
                conversation_id: &conversation_id,
                run_id: &text("run_id"),
                body: &body,
                badge,
                thread_key: &thread_key,
            };
            let Ok(payload) = payload::build_conversation(&notice, key.as_ref()) else {
                return Attempt::GiveUp("outbox.unsendable");
            };
            Push::V2(SignedPush {
                device_token: target.push_token.clone(),
                environment: target.environment.clone(),
                push_type: PushType::Alert,
                category: Some(payload::CATEGORY_ANSWER.to_string()),
                interruption: Some(interruption.to_string()),
                collapse_id: queued.collapse_id.clone(),
                urgent: false,
                payload,
            })
        }
    };
    outbox::hand_to_relay(state, device_id, &target.push_token, &push).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::engine::ChannelKind;
    use crate::llm::provider::LlmResponse;
    use crate::notifications::outbox::drain;
    use crate::notifications::outbox::tests::{pair_phone, sealed_of_the_last, with_relay_v2};
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::permissions::approvals::{self, Mode, NewApproval};
    use crate::proactive::test_support::{TestApp, set_local_hour, test_app};
    use crate::services::approvals::{Asked, ask, decide};
    use crate::services::runs::{RunInput, RunMode, RunRequest, RunTrigger, RunWatch, open_run};

    /// A conversation of the user's, and a phone that may be notified, in
    /// the middle of the day. Nothing waits for the grace.
    async fn conversation(app: &mut TestApp) -> (String, String) {
        app.state.looking.grace = Duration::ZERO;
        set_local_hour(app, 12).await;
        pair_phone(app, "push-token-1").await;
        let pipe_id = crate::proactive::deliberate::home_pipe(&app.state.db, &app.user_id)
            .await
            .unwrap();
        let thread = crate::agents::thread::create_thread(&app.state.db, &pipe_id, &app.user_id)
            .await
            .unwrap();
        (pipe_id, thread.id.to_string())
    }

    fn asks(app: &TestApp, pipe_id: &str, thread_id: &str, text: &str) -> RunRequest {
        RunRequest {
            user_id: app.user_id.clone(),
            thread_id: thread_id.to_string(),
            pipe_id: pipe_id.to_string(),
            trigger: RunTrigger::UserMessage,
            trigger_ref: None,
            mode: RunMode::Chat,
            input: RunInput::text(text),
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
        }
    }

    fn word(app: &TestApp, pipe_id: &str, thread_id: &str, kind: ConversationKind) -> Word {
        Word {
            user_id: app.user_id.clone(),
            pipe_id: pipe_id.to_string(),
            conversation_id: thread_id.to_string(),
            run_id: "run-1".into(),
            kind,
            approval_id: None,
            text: "Lisbon is lovely in May.".into(),
            since: Instant::now(),
        }
    }

    /// The rows about conversations: status and the reason one was dropped.
    async fn rows(app: &TestApp) -> Vec<(String, Option<String>)> {
        sqlx::query_as(
            "SELECT status, last_error FROM notification_outbox
             WHERE channel = 'apns_conversation' ORDER BY created_at, rowid",
        )
        .fetch_all(&app.state.db)
        .await
        .unwrap()
    }

    /// Wait until what was queued after the (zero) grace has been sent.
    async fn settled(app: &TestApp, sent: usize) {
        for _ in 0..200 {
            let done = rows(app).await;
            if done.len() >= sent && done.iter().all(|(status, _)| status != "queued") {
                drain(&app.state).await;
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
            drain(&app.state).await;
        }
        panic!("{sent} notification(s) about a conversation were expected");
    }

    #[tokio::test]
    async fn the_answer_reaches_the_phone_of_whoever_is_not_looking_and_only_the_phone_reads_it() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let (pipe_id, thread_id) = conversation(&mut app).await;
        sqlx::query("UPDATE devices SET push_env = 'sandbox'")
            .execute(&app.state.db)
            .await
            .unwrap();
        app.model
            .push(LlmResponse::Text(
                "## Lisbon\n\n**Lisbon** is lovely in May: see [the tram](https://example.test/28).".into(),
            ))
            .await;

        let request = asks(&app, &pipe_id, &thread_id, "Where should we go in May?");
        let run = open_run(&app.state, &request).await.unwrap();
        let run_id = run.id.clone();
        run.drive(&app.state, request.input).await.unwrap();
        settled(&app, 1).await;

        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 1, "one notification, not one per event");
        let (raw, body) = (&accepted[0].raw, &accepted[0].body);
        // Nothing the Selu said or was asked, in any part of the request.
        for text in ["Lisbon", "lovely", "tram", "May"] {
            assert!(!raw.contains(text), "{text} in {raw}");
        }
        assert_eq!(body["device_token"], "push-token-1");
        assert_eq!(body["environment"], "sandbox");
        assert_eq!(body["push_type"], "alert");
        assert_eq!(body["category"], "SELU_ANSWER");
        assert_eq!(body["interruption_level"], "active");
        assert_eq!(body["collapse_id"], run_id.as_str());
        let payload = &body["payload"];
        let selu_name = crate::persona::load_or_default(&app.state.db, &app.user_id)
            .await
            .name;
        let group = crate::notifications::payload::thread_key(
            &app.user_id,
            &format!("conversation\n{thread_id}"),
        );
        assert_eq!(
            payload["aps"],
            json!({
                "alert": { "title": selu_name, "body": "Your answer is ready" },
                "mutable-content": 1,
                "category": "SELU_ANSWER",
                "interruption-level": "active",
                "thread-id": group,
            })
        );
        // A tap opens the conversation, in every version of the app.
        assert_eq!(payload["thread_id"], thread_id.as_str());
        assert!(payload.get("card_id").is_none());

        // The phone, and only the phone, reads the beginning of the answer
        // — as words, without the marks — and how much waits under "For you".
        let (_, sealed) = sealed_of_the_last(&fake).await;
        assert_eq!(
            sealed,
            json!({
                "v": 1,
                "kind": "answer",
                "conversation_id": thread_id,
                "run_id": run_id,
                "body": "Lisbon Lisbon is lovely in May: see the tram.",
                "badge": 0,
            })
        );
        assert_eq!(rows(&app).await, vec![("sent".to_string(), None)]);
    }

    #[tokio::test]
    async fn nothing_is_sent_when_the_conversation_is_on_a_screen() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let (pipe_id, thread_id) = conversation(&mut app).await;
        // Long enough for the app's word to arrive, as it is outside tests.
        app.state.looking.grace = Duration::from_millis(150);
        app.model.push(LlmResponse::Text("Sun.".into())).await;

        let request = asks(&app, &pipe_id, &thread_id, "What do tomatoes need?");
        let run = open_run(&app.state, &request).await.unwrap();
        run.drive(&app.state, request.input).await.unwrap();
        // The app shows the answer and says so.
        app.state.looking.note(&app.user_id, &thread_id);
        tokio::time::sleep(Duration::from_millis(400)).await;
        drain(&app.state).await;
        assert!(rows(&app).await.is_empty());
        assert!(fake.accepted.lock().await.is_empty());

        // Having looked earlier does not count for the next answer, and
        // neither does looking at another conversation.
        app.state.looking.grace = Duration::ZERO;
        app.state.looking.note(&app.user_id, "another-conversation");
        app.model.push(LlmResponse::Text("Water.".into())).await;
        let request = asks(&app, &pipe_id, &thread_id, "And what else?");
        let run = open_run(&app.state, &request).await.unwrap();
        run.drive(&app.state, request.input).await.unwrap();
        settled(&app, 1).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        assert_eq!(sealed_of_the_last(&fake).await.1["body"], "Water.");
    }

    #[tokio::test]
    async fn a_run_that_could_not_finish_says_so() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let (pipe_id, thread_id) = conversation(&mut app).await;
        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&app.user_id)
            .execute(&app.state.db)
            .await
            .unwrap();
        app.model.fail_next(10).await;

        let request = asks(&app, &pipe_id, &thread_id, "Are you there?");
        let run = open_run(&app.state, &request).await.unwrap();
        assert!(run.drive(&app.state, request.input).await.is_err());
        settled(&app, 1).await;

        let (body, sealed) = sealed_of_the_last(&fake).await;
        let failed = "Das habe ich nicht geschafft. Öffne den Chat und versuch es noch einmal.";
        assert_eq!(body["payload"]["aps"]["alert"]["body"], failed);
        assert_eq!(sealed["kind"], "failed");
        assert_eq!(sealed["body"], failed);
        assert_eq!(fake.accepted.lock().await.len(), 1);
    }

    async fn question(app: &TestApp, pipe_id: &str, thread_id: &str, run_id: &str) -> String {
        let args = json!({});
        let asked = ask(
            &app.state,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some(run_id),
                thread_id: Some(thread_id),
                pipe_id: Some(pipe_id),
                mode: Mode::Chat,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &args,
                tool_label: "Send it",
                summary: "Send the offer to Anna",
                risk: "external",
            },
            Asked::InConversation { message: None },
        )
        .await
        .unwrap();
        asked.approval.id
    }

    #[tokio::test]
    async fn a_run_that_stops_to_ask_says_so_once_and_not_after_the_answer() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let (pipe_id, thread_id) = conversation(&mut app).await;
        let request = asks(&app, &pipe_id, &thread_id, "Send Anna the offer");
        let run = open_run(&app.state, &request).await.unwrap();

        let approval_id = question(&app, &pipe_id, &thread_id, &run.id).await;
        settled(&app, 1).await;
        let (body, sealed) = sealed_of_the_last(&fake).await;
        assert_eq!(
            body["payload"]["aps"]["alert"]["body"],
            "I need a yes or no from you to go on"
        );
        assert!(!fake.accepted.lock().await[0].raw.contains("Anna"));
        assert_eq!(body["collapse_id"], approval_id.as_str());
        assert_eq!(sealed["kind"], "question");
        assert_eq!(sealed["body"], "Send the offer to Anna");
        assert_eq!(sealed["conversation_id"], thread_id.as_str());
        // The question itself waits under "For you": it is the 1 on the icon.
        assert_eq!(sealed["badge"], 1);
        assert_eq!(fake.accepted.lock().await.len(), 1, "one, for the question");

        // Asked while somebody looks: nothing.
        app.state.looking.grace = Duration::from_millis(150);
        question(&app, &pipe_id, &thread_id, &run.id).await;
        app.state.looking.note(&app.user_id, &thread_id);
        tokio::time::sleep(Duration::from_millis(400)).await;
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);

        // Answered before the grace was over, or while the row waited to be
        // sent: there is nothing to ask any more.
        let answered = question(&app, &pipe_id, &thread_id, &run.id).await;
        decide(&app.state, &app.user_id, &answered, true, "web")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(400)).await;
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        let late = approvals::create(
            &app.state.db,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some(&run.id),
                thread_id: Some(&thread_id),
                pipe_id: Some(&pipe_id),
                mode: Mode::Chat,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &json!({}),
                tool_label: "Send it",
                summary: "Send the offer to Anna",
                risk: "external",
            },
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        {
            let _busy = app.state.outbox_lock.lock().await;
            let mut asked = word(&app, &pipe_id, &thread_id, ConversationKind::Question);
            asked.approval_id = Some(late.id.clone());
            assert_eq!(say(&app.state, &asked).await.unwrap(), 1);
            approvals::settle(
                &app.state.db,
                &app.user_id,
                &late.id,
                false,
                "web",
                chrono::Utc::now(),
            )
            .await
            .unwrap();
        }
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        assert_eq!(
            rows(&app).await.last().unwrap(),
            &(
                "dropped".to_string(),
                Some("approval.no_longer_open".to_string())
            )
        );
    }

    /// A run whose questions went onto a card is announced by that card,
    /// which has a notification of its own: the phone gets one, not two.
    #[tokio::test]
    async fn a_run_that_asks_on_a_card_is_announced_by_the_card_alone() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let (pipe_id, thread_id) = conversation(&mut app).await;
        let args = json!({ "to": "anna@example.test" });
        approvals::create(
            &app.state.db,
            &NewApproval {
                user_id: &app.user_id,
                run_id: Some("run-1"),
                thread_id: None,
                pipe_id: None,
                mode: Mode::Proactive,
                capability_id: "fixture-cap",
                tool_name: "send_it",
                call_name: "fixture-cap__send_it",
                args: &args,
                tool_label: "Send it",
                summary: "Send the offer to Anna",
                risk: "external",
            },
            chrono::Utc::now(),
        )
        .await
        .unwrap();
        crate::services::approvals::card_for_run(&app.state, &app.user_id, "run-1", &[])
            .await
            .unwrap()
            .expect("a card that asks");
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        assert_eq!(
            fake.accepted.lock().await[0].body["category"],
            "SELU_APPROVAL"
        );

        for kind in [ConversationKind::Answer, ConversationKind::Failed] {
            let ended = word(&app, &pipe_id, &thread_id, kind);
            assert_eq!(say(&app.state, &ended).await.unwrap(), 0);
        }
        drain(&app.state).await;
        assert_eq!(fake.accepted.lock().await.len(), 1);
        assert!(rows(&app).await.is_empty());
    }

    #[tokio::test]
    async fn it_follows_the_switch_for_notifications_and_the_quiet_hours() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let (pipe_id, thread_id) = conversation(&mut app).await;
        let answer = word(&app, &pipe_id, &thread_id, ConversationKind::Answer);

        // In the person's quiet hours it is there without a sound.
        set_local_hour(&app, 23).await;
        assert_eq!(say(&app.state, &answer).await.unwrap(), 1);
        settled(&app, 1).await;
        let (body, sealed) = sealed_of_the_last(&fake).await;
        assert_eq!(body["interruption_level"], "passive");
        assert_eq!(body["payload"]["aps"]["interruption-level"], "passive");
        assert_eq!(sealed["body"], "Lisbon is lovely in May.");

        // An answer without words says that it is there.
        set_local_hour(&app, 12).await;
        let mut wordless = word(&app, &pipe_id, &thread_id, ConversationKind::Answer);
        wordless.text = "  \n".into();
        assert_eq!(say(&app.state, &wordless).await.unwrap(), 1);
        settled(&app, 2).await;
        let (body, sealed) = sealed_of_the_last(&fake).await;
        assert_eq!(body["interruption_level"], "active");
        assert_eq!(sealed["body"], "Your answer is ready");

        // A phone whose key cannot be read still hears that there is one.
        sqlx::query("UPDATE devices SET payload_key_enc = 'x'")
            .execute(&app.state.db)
            .await
            .unwrap();
        assert_eq!(say(&app.state, &answer).await.unwrap(), 1);
        settled(&app, 3).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 3);
        assert!(accepted[2].body["payload"].get("enc").is_none());
        assert!(!accepted[2].raw.contains("Lisbon"));
        assert_eq!(
            accepted[2].body["payload"]["aps"]["alert"]["body"],
            "Your answer is ready"
        );

        // Phones are not to be notified: nothing is queued.
        crate::notifications::settings::set_push_enabled(&app.state.db, false)
            .await
            .unwrap();
        assert_eq!(say(&app.state, &answer).await.unwrap(), 0);
        assert_eq!(rows(&app).await.len(), 3);
    }

    /// The relay as it runs today is told what the notification says, as
    /// it is for a card, and rings for everything: so not in quiet hours.
    #[tokio::test]
    async fn the_first_relay_is_handed_the_conversation_to_open() {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        let (pipe_id, thread_id) = conversation(&mut app).await;
        let answer = word(&app, &pipe_id, &thread_id, ConversationKind::Answer);

        set_local_hour(&app, 23).await;
        assert_eq!(say(&app.state, &answer).await.unwrap(), 0);
        set_local_hour(&app, 12).await;
        assert_eq!(say(&app.state, &answer).await.unwrap(), 1);
        settled(&app, 1).await;
        let instance_id = crate::persistence::db::get_instance_id(&app.state.db)
            .await
            .unwrap();
        let selu_name = crate::persona::load_or_default(&app.state.db, &app.user_id)
            .await
            .name;
        assert_eq!(
            *relay.all.lock().await,
            vec![Push::V1(Legacy::Conversation {
                instance_id,
                device_token: "push-token-1".into(),
                pipe_id,
                conversation_id: thread_id,
                title: selu_name,
                body: "Lisbon is lovely in May.".into(),
            })]
        );
    }

    #[test]
    fn what_the_selu_wrote_is_shown_as_words() {
        assert_eq!(
            plain(
                "# Plan\n\n**Monday**: call `Anna`.\n\n- buy milk\n> she said so\n\n---\nSee [the list](https://example.test/a?b=(c)) and [this]."
            ),
            "Plan Monday: call Anna. - buy milk she said so See the list) and [this]."
        );
        assert_eq!(plain("  \n\n"), "");
        assert_eq!(
            plain("2 * 3 = 6, snake_case stays"),
            "2 * 3 = 6, snake_case stays"
        );
        assert_eq!(
            plain("Grüße aus [Köln](https://k.example)!"),
            "Grüße aus Köln!"
        );
    }

    #[test]
    fn looking_counts_from_the_moment_asked_about() {
        let looking = Looking::default();
        let before = Instant::now();
        assert!(!looking.since("user", "conversation", before));
        looking.note("user", "conversation");
        assert!(looking.since("user", "conversation", before));
        assert!(!looking.since("user", "other", before));
        assert!(!looking.since("someone-else", "conversation", before));
        std::thread::sleep(Duration::from_millis(2));
        assert!(!looking.since("user", "conversation", Instant::now()));
    }
}
