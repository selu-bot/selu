//! A card is put away when what it needed is dealt with — and stays when it
//! is not. No real model and no real skill: the model is scripted, and the
//! skill is a stand-in core has never heard of; every name of it is read
//! from its own files.

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::agents::engine::{
    AboutCard, ChannelKind, TurnExtras, TurnParams, noop_sender, run_turn,
};
use crate::llm::provider::LlmResponse;
use crate::notifications::outbox::tests::{pair_phone, proposal, with_relay_v2};
use crate::notifications::{badge, withdraw};
use crate::proactive::cards::{Card, UserState};
use crate::proactive::test_support::{Fixture, TestApp, answering, install_fixture, test_app};

/// The stand-in skill, with the tool that changes something and the one
/// that reads an item in full.
struct Letters {
    fixture: Fixture,
    /// `<capability>__<tool>`, as the model calls the tool that writes back.
    write_back: String,
    /// The bare names, as the stand-in answers them.
    write_back_tool: String,
    read_tool: String,
}

async fn letters(app: &TestApp) -> Letters {
    let fixture = install_fixture(app, "says-when-dealt-with").await;
    fixture.set_up(app).await;
    crate::providers::watch::reconcile(&app.state)
        .await
        .unwrap();
    let write_back_tool = fixture
        .declared_tools
        .iter()
        .find(|(_, risk)| risk.as_deref().is_some_and(|risk| risk != "read"))
        .map(|(name, _)| name.clone())
        .expect("the fixture has a tool that changes something");
    Letters {
        write_back: format!("{}__{write_back_tool}", fixture.capability_id),
        write_back_tool,
        read_tool: fixture.text("/signals/0/detail/tool"),
        fixture,
    }
}

/// A signal of one of the stand-in's kinds, as its watcher would bring it.
async fn signal(app: &TestApp, letters: &Letters, kind: usize, id: &str) -> String {
    let signal_id = format!("signal-{id}");
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                              occurred_at, status, tier)
         VALUES (?, ?, ?, ?, ?, 'Karin: Kommst du Samstag?', ?, '2026-12-20T08:00:00.000Z',
                 'handled', 2)",
    )
    .bind(&signal_id)
    .bind(&app.user_id)
    .bind(&letters.fixture.provider_id)
    .bind(letters.fixture.kind(kind))
    .bind(&signal_id)
    .bind(
        json!({ "item": { "id": id, "from_name": "Karin", "excerpt": "Kommst du Samstag?" } })
            .to_string(),
    )
    .execute(&app.state.db)
    .await
    .unwrap();
    signal_id
}

/// A card in front of the person, made from the given signals.
async fn card(app: &TestApp, title: &str, signals: &[String]) -> Card {
    let mut asks = proposal(title, 60);
    asks.topic_key = format!("topic:{}", title.to_lowercase());
    cards::insert(
        &app.state.db,
        &app.user_id,
        &asks,
        "notify",
        None,
        Some("look"),
        signals,
    )
    .await
    .unwrap()
}

async fn status(app: &TestApp, card: &Card) -> String {
    cards::get(&app.state.db, &app.user_id, &card.id)
        .await
        .unwrap()
        .unwrap()
        .status
}

async fn waiting(app: &TestApp) -> i64 {
    cards::count_waiting(&app.state.db, &app.user_id, Utc::now())
        .await
        .unwrap()
}

/// What "What I did" says about cards that were put away, oldest first.
async fn entries(app: &TestApp) -> Vec<(String, String, String, bool)> {
    crate::activity::list(&app.state.db, &app.user_id, None, 50)
        .await
        .unwrap()
        .into_iter()
        .rev()
        .filter(|entry| entry.card_id.is_some() || entry.kind == crate::activity::UNDONE)
        .map(|entry| (entry.id, entry.kind, entry.summary, entry.can_undo))
        .collect()
}

/// One message of the person in the chat with their Selu, as the app sends
/// it: about a card when it answers one.
async fn say(app: &TestApp, message: &str, about: Option<&Card>) -> String {
    let (pipe_id, thread_id) =
        crate::notifications::outbox::main_thread(&app.state.db, &app.user_id)
            .await
            .unwrap();
    if let Some(card) = about {
        crate::services::cards::set_state(&app.state, &app.user_id, &card.id, UserState::Opened)
            .await
            .unwrap();
    }
    run_turn(
        &app.state,
        TurnParams {
            pipe_id,
            user_id: app.user_id.clone(),
            message: message.to_string(),
            thread_id,
            channel_kind: ChannelKind::Interactive,
            skip_user_persist: false,
            client_message_id: None,
            enable_streaming: false,
            inbound_attachments: Vec::new(),
            location_context: None,
            proactive: None,
            run_id: None,
            trail: RunTrail::chat(uuid::Uuid::new_v4().to_string()),
            extras: TurnExtras {
                about_card: about.map(AboutCard::of),
                ..Default::default()
            },
        },
        noop_sender(),
    )
    .await
    .unwrap()
    .reply_text
}

fn put_away(card: &Card, because: &str, reason: &str) -> (&'static str, Value) {
    (
        PUT_CARD_AWAY,
        json!({ "card_id": card.id, "because": because, "reason": reason }),
    )
}

/// What the tool answered the model the last time it was called.
async fn tool_said(app: &TestApp) -> Value {
    let (_, thread_id) = crate::notifications::outbox::main_thread(&app.state.db, &app.user_id)
        .await
        .unwrap();
    let said: String = sqlx::query_scalar(
        "SELECT content FROM messages WHERE thread_id = ? AND role = 'tool'
           AND content LIKE '%put_away%' ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(&thread_id)
    .fetch_one(&app.state.db)
    .await
    .expect("the Selu called the tool");
    serde_json::from_str(&said).unwrap()
}

/// Whether a model call of the last message's turn was offered the tool.
async fn offered(app: &TestApp) -> bool {
    let calls = app.model.calls().await;
    let turn_began = calls
        .iter()
        .rposition(|call| {
            call.text().contains("## What you told on your own") && {
                let last = call
                    .messages
                    .last()
                    .map(|m| m.content.as_text().to_string());
                last.is_some_and(|last| last.starts_with("[Sent: "))
            }
        })
        .expect("a turn ran");
    calls[turn_began]
        .tool_names
        .iter()
        .any(|name| name == PUT_CARD_AWAY)
}

// ── After a reply to a card ──────────────────────────────────────────────────

/// Jan answers the card, the Selu sends the answer after his yes: the card
/// is done, the number on the phone goes down, "What I did" says so, and
/// Undo brings the card back as it was — for good.
#[tokio::test]
async fn a_reply_that_is_carried_out_after_a_yes_puts_the_card_away() {
    let mut app = test_app().await;
    let relay = with_relay_v2(&mut app).await;
    pair_phone(&app, "push-token-1").await;
    let letters = letters(&app).await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    let other = card(&app, "Stromzähler ablesen", &[]).await;
    assert_eq!(waiting(&app).await, 2);
    // The phone showed a notification for each.
    for told in [&karin, &other] {
        crate::notifications::outbox::announce_again(
            &app.state,
            &app.user_id,
            told,
            crate::proactive::delivery::Decision::Notify,
        )
        .await;
    }
    crate::notifications::outbox::drain(&app.state).await;
    let reported = app.state.badge.asked(&app.user_id);
    badge::tell(&app.state, &app.user_id).await;
    let mut stream = app.state.conversation_events.subscribe();

    letters
        .fixture
        .fake
        .respond(&letters.write_back_tool, json!({ "sent": true }))
        .await;
    app.model
        .push_tool_call(
            &letters.write_back,
            json!({ "letter": "l-1", "text": "Ja, gern!" }),
        )
        .await;
    let (tool, args) = put_away(&karin, "carried_out", "du ihr geantwortet hast.");
    app.model.push_tool_call(tool, args).await;
    app.model
        .push(LlmResponse::Text(
            "Ist raus – die Karte habe ich weggelegt.".into(),
        ))
        .await;
    let _jan = answering(&app, true);
    let reply = say(&app, "Schreib ihr, dass ich komme", Some(&karin)).await;

    // Said inside the answer the Selu gives anyway, and nowhere else.
    assert_eq!(reply, "Ist raus – die Karte habe ich weggelegt.");
    assert!(offered(&app).await);
    assert_eq!(tool_said(&app).await["put_away"], true);
    assert_eq!(
        letters
            .fixture
            .fake
            .calls_of(&letters.write_back_tool)
            .await
            .len(),
        1
    );

    // The state a person's own "done" uses; the other card is untouched.
    assert_eq!(status(&app, &karin).await, "dismissed");
    assert_eq!(status(&app, &other).await, "delivered");
    assert_eq!(waiting(&app).await, 1);
    // Every open client is told — the web and the phone drop the card
    // without a reload — and the phone's icon gets the new number.
    let mut dropped = false;
    while let Ok(event) = stream.try_recv() {
        if event.event_type == "card.updated" && event.payload["card"]["id"] == karin.id.as_str() {
            dropped = event.payload["card"]["status"] == "dismissed";
        }
    }
    assert!(dropped, "card.updated with the card as dismissed");
    assert_eq!(badge::tell(&app.state, &app.user_id).await, 1);
    let pushed = relay.accepted.lock().await.last().unwrap().body["payload"].clone();
    assert_eq!(pushed, json!({ "aps": { "badge": 1 } }));
    // And in a push of its own the app is woken to take down the
    // notification of the card that went — not the other one's.
    assert!(app.state.badge.asked(&app.user_id) > reported);
    assert_eq!(withdraw::tell(&app.state, &app.user_id).await, 1);
    let wake = withdraw::tests::silent(&relay).await.pop().unwrap();
    assert_eq!(wake["payload"]["aps"], json!({ "content-available": 1 }));
    assert_eq!(
        wake["payload"]["selu"]["settled"]["cards"],
        json!([karin.id.as_str()])
    );

    // "What I did": a sentence with the reason, and a way back.
    let written = entries(&app).await;
    let (entry_id, kind, summary, can_undo) = written.last().unwrap().clone();
    assert_eq!(kind, "did");
    assert_eq!(
        summary,
        "Put away “Karin: Kommst du Samstag?” because du ihr geantwortet hast."
    );
    assert!(can_undo);
    // Learned as a card that led to something, like a button that was used.
    let acted: i64 =
        sqlx::query_scalar("SELECT acted FROM attention_stats WHERE user_id = ? AND topic_key = ?")
            .bind(&app.user_id)
            .bind("topic:karin: kommst du samstag?")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(acted, 1);

    // Undo: the card is back as it was, and counts again.
    let undone = crate::activity::undo::start(&app.state, &app.user_id, &entry_id)
        .await
        .unwrap();
    assert_eq!(undone.status, "done");
    assert!(undone.entry.undone_at.is_some() && !undone.entry.can_undo);
    assert_eq!(status(&app, &karin).await, "opened");
    assert_eq!(waiting(&app).await, 2);
    assert_eq!(badge::tell(&app.state, &app.user_id).await, 1);
    // Nothing more is said about its notification.
    assert_eq!(withdraw::tell(&app.state, &app.user_id).await, 0);
    let acted: i64 =
        sqlx::query_scalar("SELECT acted FROM attention_stats WHERE user_id = ? AND topic_key = ?")
            .bind(&app.user_id)
            .bind("topic:karin: kommst du samstag?")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(acted, 0);
    let last = entries(&app).await.last().unwrap().clone();
    assert_eq!(last.1, "undone");
    // A second Undo finds nothing to take back.
    assert!(matches!(
        crate::activity::undo::start(&app.state, &app.user_id, &entry_id).await,
        Err(crate::activity::undo::UndoError::AlreadyUndone)
    ));

    // What Jan brought back is not put away for the same reason again,
    // even when the same thing is carried out once more.
    app.model
        .push_tool_call(
            &letters.write_back,
            json!({ "letter": "l-1", "text": "Bis Samstag!" }),
        )
        .await;
    let (tool, args) = put_away(&karin, "carried_out", "du ihr geantwortet hast");
    app.model.push_tool_call(tool, args).await;
    app.model.push(LlmResponse::Text("Ist raus.".into())).await;
    say(&app, "Schreib ihr noch: bis Samstag", Some(&karin)).await;
    assert_eq!(tool_said(&app).await["put_away"], false);
    assert_eq!(status(&app, &karin).await, "opened");
    assert_eq!(waiting(&app).await, 2);
}

/// "Das hat sich erledigt": nothing is carried out, and the card goes —
/// counted like the person's own done.
#[tokio::test]
async fn a_card_the_person_says_needs_nothing_is_put_away() {
    let app = test_app().await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    let (tool, args) = put_away(
        &karin,
        "not_needed",
        "because you said it has sorted itself out.",
    );
    app.model.push_tool_call(tool, args).await;
    app.model
        .push(LlmResponse::Text("Alright, I've put it away.".into()))
        .await;
    say(&app, "Das hat sich erledigt", Some(&karin)).await;

    assert_eq!(status(&app, &karin).await, "dismissed");
    assert_eq!(waiting(&app).await, 0);
    let written = entries(&app).await;
    assert_eq!(
        written.last().unwrap().2,
        "Put away “Karin: Kommst du Samstag?” because you said it has sorted itself out."
    );
    let dismissed: i64 = sqlx::query_scalar(
        "SELECT dismissed FROM attention_stats WHERE user_id = ? AND topic_key = ?",
    )
    .bind(&app.user_id)
    .bind("topic:karin: kommst du samstag?")
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(dismissed, 1);
}

/// A question about the card, or a draft that waits for a yes: nothing was
/// carried out, so the card stays whatever the model says.
#[tokio::test]
async fn a_question_or_a_draft_leaves_the_card_where_it_is() {
    let app = test_app().await;
    let _letters = letters(&app).await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;

    // He only asks. A model that behaves does not call the tool at all …
    app.model
        .push(LlmResponse::Text("Sie fragt wegen Samstag.".into()))
        .await;
    say(&app, "Was will sie genau?", Some(&karin)).await;
    assert!(offered(&app).await);
    assert_eq!(status(&app, &karin).await, "opened");

    // … and one that claims it was carried out is not believed: no tool
    // that changes something ran in the turn.
    let (tool, args) = put_away(&karin, "carried_out", "du ihr geantwortet hast");
    app.model.push_tool_call(tool, args).await;
    app.model
        .push(LlmResponse::Text(
            "Mein Vorschlag: „Ja, gern!“ – soll ich das so schicken?".into(),
        ))
        .await;
    say(&app, "Schreib ihr was Nettes", Some(&karin)).await;
    let said = tool_said(&app).await;
    assert_eq!(said["put_away"], false);
    assert!(
        said["card_stays"]
            .as_str()
            .unwrap()
            .contains("Nothing was carried out")
    );
    assert_eq!(status(&app, &karin).await, "opened");
    assert_eq!(waiting(&app).await, 1);
    assert!(entries(&app).await.is_empty());
}

/// The tool that should have done it failed: the card stays.
#[tokio::test]
async fn a_failed_action_leaves_the_card_where_it_is() {
    let app = test_app().await;
    let letters = letters(&app).await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    letters
        .fixture
        .fake
        .fail_next(&letters.write_back_tool, 1)
        .await;
    app.model
        .push_tool_call(
            &letters.write_back,
            json!({ "letter": "l-1", "text": "Ja, gern!" }),
        )
        .await;
    let (tool, args) = put_away(&karin, "carried_out", "du ihr geantwortet hast");
    app.model.push_tool_call(tool, args).await;
    app.model
        .push(LlmResponse::Text("Das hat leider nicht geklappt.".into()))
        .await;
    let _jan = answering(&app, true);
    say(&app, "Schreib ihr, dass ich komme", Some(&karin)).await;

    let said = tool_said(&app).await;
    assert_eq!(said["put_away"], false);
    assert!(
        said["card_stays"]
            .as_str()
            .unwrap()
            .contains("did not work")
    );
    assert_eq!(status(&app, &karin).await, "opened");
    assert_eq!(waiting(&app).await, 1);
}

/// He says no when asked: nothing was sent, the card stays.
#[tokio::test]
async fn a_refused_question_leaves_the_card_where_it_is() {
    let app = test_app().await;
    let letters = letters(&app).await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    app.model
        .push_tool_call(
            &letters.write_back,
            json!({ "letter": "l-1", "text": "Ja, gern!" }),
        )
        .await;
    let (tool, args) = put_away(&karin, "carried_out", "du ihr geantwortet hast");
    app.model.push_tool_call(tool, args).await;
    app.model
        .push(LlmResponse::Text("Okay, ich schicke nichts.".into()))
        .await;
    let _jan = answering(&app, false);
    say(&app, "Schreib ihr, dass ich komme", Some(&karin)).await;

    assert!(
        letters
            .fixture
            .fake
            .calls_of(&letters.write_back_tool)
            .await
            .is_empty()
    );
    let said = tool_said(&app).await;
    assert_eq!(said["put_away"], false);
    assert!(said["card_stays"].as_str().unwrap().contains("said no"));
    assert_eq!(status(&app, &karin).await, "opened");
    assert_eq!(waiting(&app).await, 1);
}

/// A question that still waits for an answer keeps the card open, also
/// when the person says it needs nothing: they have something to answer.
#[tokio::test]
async fn an_open_question_keeps_the_card_open() {
    use crate::permissions::approvals::{self, Mode, NewApproval};
    let app = test_app().await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    let (_, thread_id) = crate::notifications::outbox::main_thread(&app.state.db, &app.user_id)
        .await
        .unwrap();
    let args = json!({});
    approvals::create(
        &app.state.db,
        &NewApproval {
            user_id: &app.user_id,
            run_id: Some("an-earlier-run"),
            thread_id: Some(&thread_id),
            pipe_id: None,
            mode: Mode::Chat,
            capability_id: "fixture-cap",
            tool_name: "send_it",
            call_name: "fixture-cap__send_it",
            args: &args,
            tool_label: "Send it",
            summary: "Send the answer to Karin",
            risk: "external",
        },
        Utc::now(),
    )
    .await
    .unwrap();
    let (tool, args) = put_away(&karin, "not_needed", "you said so");
    app.model.push_tool_call(tool, args).await;
    app.model.push(LlmResponse::Text("Okay.".into())).await;
    say(&app, "Passt schon", Some(&karin)).await;

    let said = tool_said(&app).await;
    assert_eq!(said["put_away"], false);
    assert!(said["card_stays"].as_str().unwrap().contains("still waits"));
    assert_eq!(status(&app, &karin).await, "opened");
}

/// A turn about card A cannot close card B — by its id, by its title, or
/// at all when the turn is about no card.
#[tokio::test]
async fn only_the_card_the_exchange_is_about_can_be_put_away() {
    let app = test_app().await;
    let a = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    let b = card(&app, "Karin: Kommst du Samstag?", &[]).await;

    for named in [b.id.as_str(), "Karin: Kommst du Samstag?", ""] {
        app.model
            .push_tool_call(
                PUT_CARD_AWAY,
                json!({ "card_id": named, "because": "not_needed", "reason": "you said so" }),
            )
            .await;
        app.model.push(LlmResponse::Text("Okay.".into())).await;
        say(&app, "Das hat sich erledigt", Some(&a)).await;
        let said = tool_said(&app).await;
        assert_eq!(said["put_away"], false, "named {named:?}");
        assert!(
            said["card_stays"]
                .as_str()
                .unwrap()
                .contains("not the card")
        );
    }
    assert_eq!(status(&app, &a).await, "opened");
    assert_eq!(status(&app, &b).await, "pending");

    // Somebody else's Selu cannot reach it either.
    let stranger = crate::devices::registry::tests::seed_user(&app.state.db).await;
    assert!(
        crate::services::cards::put_away(
            &app.state,
            &stranger,
            &a.id,
            Because::NotNeeded,
            None,
            None
        )
        .await
        .unwrap()
        .is_none()
    );
    assert_eq!(waiting(&app).await, 2);
}

/// A chat that is about no card is not offered the tool, and a call of it
/// does nothing.
#[tokio::test]
async fn a_turn_about_no_card_has_no_way_to_put_one_away() {
    let app = test_app().await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    let (tool, args) = put_away(&karin, "not_needed", "you said so");
    app.model.push_tool_call(tool, args).await;
    app.model.push(LlmResponse::Text("Okay.".into())).await;
    say(&app, "Alles erledigt für heute", None).await;
    assert!(!offered(&app).await);
    assert_eq!(status(&app, &karin).await, "pending");
    assert_eq!(waiting(&app).await, 1);
}

/// The draft is answered with a plain "ja" that names no card: the
/// exchange is still about the card, so carrying it out then closes it.
#[tokio::test]
async fn the_yes_that_follows_a_draft_still_belongs_to_the_card() {
    let app = test_app().await;
    let letters = letters(&app).await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    app.model
        .push(LlmResponse::Text("„Ja, gern!“ – so schicken?".into()))
        .await;
    say(&app, "Schreib ihr was Nettes", Some(&karin)).await;
    assert_eq!(status(&app, &karin).await, "opened");

    letters
        .fixture
        .fake
        .respond(&letters.write_back_tool, json!({ "sent": true }))
        .await;
    app.model
        .push_tool_call(
            &letters.write_back,
            json!({ "letter": "l-1", "text": "Ja, gern!" }),
        )
        .await;
    let (tool, args) = put_away(&karin, "carried_out", "du ihr geantwortet hast");
    app.model.push_tool_call(tool, args).await;
    app.model.push(LlmResponse::Text("Ist raus.".into())).await;
    let _jan = answering(&app, true);
    say(&app, "Ja", None).await;
    assert!(offered(&app).await);
    assert_eq!(status(&app, &karin).await, "dismissed");

    // Long after, a message about nothing in particular reaches no card.
    sqlx::query("UPDATE messages SET created_at = '2026-01-01T00:00:00.000' WHERE role = 'user'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        card_in_reach(
            &app.state.db,
            &app.user_id,
            &crate::notifications::outbox::main_thread(&app.state.db, &app.user_id)
                .await
                .unwrap()
                .1,
            Utc::now()
        )
        .await
        .unwrap(),
        None
    );
}

// ── Without a reply ──────────────────────────────────────────────────────────

/// Jan answers Karin on his phone. The stand-in skill first says he only
/// opened the letter — the card stays — and then that he wrote back: the
/// card is put away without a model being asked and without a word in the
/// chat. Undo brings it back, and it is not asked about again.
#[tokio::test]
async fn a_card_dealt_with_elsewhere_is_put_away_by_the_recheck_and_read_alone_is_not_enough() {
    let app = test_app().await;
    let letters = letters(&app).await;
    let from = signal(&app, &letters, 0, "l-1").await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[from]).await;
    let model_calls = app.model.calls().await.len();
    let messages_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    let path = letters.fixture.text("/signals/0/detail/dealt_with");
    let field = path.trim_start_matches("$.").to_string();
    let now = Utc::now();

    // Not due yet: nothing is asked.
    assert_eq!(check_due(&app.state, now).await.unwrap(), 0);
    assert!(
        letters
            .fixture
            .fake
            .calls_of(&letters.read_tool)
            .await
            .is_empty()
    );

    // Opened, not written back: not dealt with.
    letters
        .fixture
        .fake
        .respond(
            &letters.read_tool,
            json!({ "opened": true, field.clone(): false }),
        )
        .await;
    let first = now + Duration::minutes(3);
    assert_eq!(check_due(&app.state, first).await.unwrap(), 0);
    let asked = letters.fixture.fake.calls_of(&letters.read_tool).await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].args, json!({ "letter": "l-1" }));
    assert_eq!(status(&app, &karin).await, "pending");
    // The next ask comes later, not at once.
    assert_eq!(check_due(&app.state, first).await.unwrap(), 0);
    assert_eq!(
        letters
            .fixture
            .fake
            .calls_of(&letters.read_tool)
            .await
            .len(),
        1
    );

    // A skill that cannot be reached, or says something that is not a
    // plain yes, leaves the card open too.
    letters.fixture.fake.fail_next(&letters.read_tool, 1).await;
    let second = first + Duration::minutes(6);
    assert_eq!(check_due(&app.state, second).await.unwrap(), 0);
    letters
        .fixture
        .fake
        .respond(&letters.read_tool, json!({ field.clone(): "yes" }))
        .await;
    let third = second + Duration::minutes(11);
    assert_eq!(check_due(&app.state, third).await.unwrap(), 0);
    assert_eq!(status(&app, &karin).await, "pending");

    // Written back: dealt with.
    letters
        .fixture
        .fake
        .respond(
            &letters.read_tool,
            json!({ "opened": true, field.clone(): true }),
        )
        .await;
    let fourth = third + Duration::minutes(21);
    let reported = app.state.badge.asked(&app.user_id);
    assert_eq!(check_due(&app.state, fourth).await.unwrap(), 1);
    assert_eq!(status(&app, &karin).await, "dismissed");
    // Reported on the path that tells the phones: the number, and the
    // notification to take down.
    assert!(app.state.badge.asked(&app.user_id) > reported);
    assert_eq!(waiting(&app).await, 0);
    let written = entries(&app).await;
    let (entry_id, _, summary, can_undo) = written.last().unwrap().clone();
    assert_eq!(
        summary,
        "Put away “Karin: Kommst du Samstag?” because you have dealt with it yourself."
    );
    assert!(can_undo);
    // No model, and nothing said in the chat.
    assert_eq!(app.model.calls().await.len(), model_calls);
    let messages_after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(messages_after, messages_before);
    // Not counted for or against the card: he may have answered anyway.
    let counted: Option<(i64, i64)> = sqlx::query_as(
        "SELECT acted, dismissed FROM attention_stats WHERE user_id = ? AND topic_key = ?",
    )
    .bind(&app.user_id)
    .bind("topic:karin: kommst du samstag?")
    .fetch_optional(&app.state.db)
    .await
    .unwrap();
    assert!(matches!(counted, None | Some((0, 0))));

    // Undo is respected: the card is back and is left alone from here on.
    crate::activity::undo::start(&app.state, &app.user_id, &entry_id)
        .await
        .unwrap();
    assert_eq!(status(&app, &karin).await, "pending");
    let asked_before = letters
        .fixture
        .fake
        .calls_of(&letters.read_tool)
        .await
        .len();
    assert_eq!(
        check_due(&app.state, fourth + Duration::days(1))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        letters
            .fixture
            .fake
            .calls_of(&letters.read_tool)
            .await
            .len(),
        asked_before
    );
    assert_eq!(status(&app, &karin).await, "pending");
}

/// A card about several things is dealt with only when all of them are,
/// and one whose source cannot say is never asked about.
#[tokio::test]
async fn a_card_about_several_things_goes_only_when_all_are_dealt_with() {
    let app = test_app().await;
    let letters = letters(&app).await;
    let field = letters
        .fixture
        .text("/signals/0/detail/dealt_with")
        .trim_start_matches("$.")
        .to_string();
    let one = signal(&app, &letters, 0, "l-1").await;
    let two = signal(&app, &letters, 0, "l-2").await;
    let both = card(&app, "Zwei Briefe von Karin", &[one.clone(), two]).await;
    // A flyer's kind does not say where its result tells that it is dealt
    // with: a card that rests on one is never asked about.
    let flyer = signal(&app, &letters, 1, "f-1").await;
    let mixed = card(&app, "Brief und Zettel", &[one, flyer]).await;
    // Neither is one that came from nothing a skill reported.
    let plain = card(&app, "Aus dem Tag heraus", &[]).await;
    let planned: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT title, dealt_check_at FROM cards ORDER BY title")
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    let planned: Vec<(&str, bool)> = planned
        .iter()
        .map(|(title, at)| (title.as_str(), at.is_some()))
        .collect();
    assert_eq!(
        planned,
        vec![
            ("Aus dem Tag heraus", false),
            ("Brief und Zettel", false),
            ("Zwei Briefe von Karin", true)
        ]
    );

    // One of the two is answered, the other is not.
    letters
        .fixture
        .fake
        .respond_once(&letters.read_tool, json!({ field.clone(): true }))
        .await;
    letters
        .fixture
        .fake
        .respond(&letters.read_tool, json!({ field.clone(): false }))
        .await;
    let now = Utc::now() + Duration::minutes(3);
    assert_eq!(check_due(&app.state, now).await.unwrap(), 0);
    assert_eq!(status(&app, &both).await, "pending");

    letters
        .fixture
        .fake
        .respond(&letters.read_tool, json!({ field: true }))
        .await;
    assert_eq!(
        check_due(&app.state, now + Duration::minutes(6))
            .await
            .unwrap(),
        1
    );
    assert_eq!(status(&app, &both).await, "dismissed");
    assert_eq!(status(&app, &mixed).await, "pending");
    assert_eq!(status(&app, &plain).await, "pending");
}

/// A card the person has put away themselves, or that left by itself, is
/// not asked about any more; and the asks end.
#[tokio::test]
async fn the_recheck_stops_with_the_card_and_after_its_last_ask() {
    let app = test_app().await;
    let letters = letters(&app).await;
    let from = signal(&app, &letters, 0, "l-1").await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[from]).await;
    crate::services::cards::set_state(&app.state, &app.user_id, &karin.id, UserState::Dismissed)
        .await
        .unwrap();
    assert_eq!(
        check_due(&app.state, Utc::now() + Duration::minutes(3))
            .await
            .unwrap(),
        0
    );
    assert!(
        letters
            .fixture
            .fake
            .calls_of(&letters.read_tool)
            .await
            .is_empty()
    );
    let next: Option<String> = sqlx::query_scalar("SELECT dealt_check_at FROM cards WHERE id = ?")
        .bind(&karin.id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(next, None);

    let now = Utc::now();
    assert_eq!(next_check(1, now), Some(now + Duration::minutes(5)));
    assert_eq!(next_check(3, now), Some(now + Duration::minutes(20)));
    assert_eq!(next_check(40, now), Some(now + Duration::minutes(60)));
    assert_eq!(next_check(MAX_CHECKS, now), None);
}

// ── What follows from it ─────────────────────────────────────────────────────

/// A repeat of the same matter finds the card that was put away and is
/// merged into it: nothing new is raised, as after a person's own done.
#[tokio::test]
async fn a_put_away_card_absorbs_a_repeat_of_the_same_matter() {
    use crate::proactive::delivery::{self, Policy};
    let app = test_app().await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    crate::services::cards::put_away(
        &app.state,
        &app.user_id,
        &karin.id,
        Because::DealtWithElsewhere,
        None,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let persona = crate::persona::load_or_default(&app.state.db, &app.user_id).await;
    let moment = delivery::load_state(
        &app.state.db,
        &app.user_id,
        "topic:karin: kommst du samstag?",
        chrono_tz::UTC,
        Utc::now(),
        &Policy::for_persona(&persona),
    )
    .await
    .unwrap();
    assert_eq!(moment.same_topic_card.as_deref(), Some(karin.id.as_str()));
}

/// The chat is told who put the card away, so a later turn does not take
/// it for something the person did.
#[tokio::test]
async fn a_later_turn_reads_that_the_selu_put_the_card_away() {
    let app = test_app().await;
    let karin = card(&app, "Karin: Kommst du Samstag?", &[]).await;
    crate::services::cards::put_away(
        &app.state,
        &app.user_id,
        &karin.id,
        Because::CarriedOut,
        Some("you answered her"),
        None,
    )
    .await
    .unwrap()
    .unwrap();
    let about = crate::agents::told::about_card(
        &app.state.db,
        &app.user_id,
        &karin.id,
        None,
        true,
        chrono_tz::UTC,
    )
    .await
    .unwrap();
    assert!(about.contains("You have put it away yourself"), "{about}");
}

#[test]
fn the_record_is_a_sentence_with_the_reason_in_both_languages() {
    let title = "Karin: Kommst du   Samstag?";
    assert_eq!(
        sentence(
            "en",
            title,
            Because::CarriedOut,
            Some("because you answered her.")
        ),
        "Put away “Karin: Kommst du Samstag?” because you answered her."
    );
    assert_eq!(
        sentence(
            "de",
            title,
            Because::CarriedOut,
            Some("Weil du ihr geantwortet hast")
        ),
        "„Karin: Kommst du Samstag?“ weggelegt, weil du ihr geantwortet hast."
    );
    assert_eq!(
        sentence("de", title, Because::DealtWithElsewhere, None),
        "„Karin: Kommst du Samstag?“ weggelegt, weil du dich selbst darum gekümmert hast."
    );
    assert_eq!(
        sentence("en", title, Because::NotNeeded, Some("  ")),
        "Put away “Karin: Kommst du Samstag?” because you said it needs nothing more."
    );
    assert_eq!(plain("de"), "Eine Karte weggelegt");
    // What the Selu may say itself: never that it was dealt with elsewhere.
    assert_eq!(Because::said_by_the_selu("dealt_with_elsewhere"), None);
    assert_eq!(
        Because::said_by_the_selu("carried_out"),
        Some(Because::CarriedOut)
    );
}
