use super::*;
use crate::permissions::tool_policy::{self, Risk, ToolPolicy};
use crate::proactive::cards::UserState;
use crate::proactive::deliberate::run_for_user;
use crate::proactive::test_support::{TestApp, set_independence, test_app};
use crate::proactive::tools::PROPOSE_CARD;
use crate::services::cards as card_service;
use chrono::NaiveTime;

const KIND: &str = "skill:ledger.entry";

async fn waiting_signal(app: &TestApp, id: &str) {
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                              occurred_at, received_at, status, tier)
         VALUES (?, ?, 'skill:ledger', ?, ?, 'An entry', '{}',
                 '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 'escalated', 1)",
    )
    .bind(id)
    .bind(&app.user_id)
    .bind(KIND)
    .bind(id)
    .execute(&app.state.db)
    .await
    .unwrap();
}

/// A card as a look the Selu took on its own makes it.
async fn card_from_a_look(app: &TestApp, title: &str) -> Card {
    waiting_signal(app, &format!("signal-{title}")).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({ "title": title, "body_md": "Details.", "why": "It matters this week.",
                    "topic_key": format!("topic:{title}"), "importance": 85, "urgency": "now" }),
        )
        .await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    let id: String = sqlx::query_scalar("SELECT id FROM cards WHERE title = ?")
        .bind(title)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    cards::get(&app.state.db, &app.user_id, &id)
        .await
        .unwrap()
        .unwrap()
}

/// The rule about the fixture's kind: (state, effect, active).
async fn rule(app: &TestApp) -> Option<(String, String, i64)> {
    sqlx::query_as(
        "SELECT state, effect, active FROM attention_rules WHERE user_id = ? AND topic_key = ?",
    )
    .bind(&app.user_id)
    .bind(KIND)
    .fetch_optional(&app.state.db)
    .await
    .unwrap()
}

async fn question_card(app: &TestApp, prefix: &str) -> Card {
    let id: String = sqlx::query_scalar(
        "SELECT id FROM cards WHERE user_id = ? AND topic_key LIKE ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&app.user_id)
    .bind(format!("{prefix}%"))
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    cards::get(&app.state.db, &app.user_id, &id)
        .await
        .unwrap()
        .unwrap()
}

async fn learned_entries(app: &TestApp) -> Vec<String> {
    sqlx::query_scalar("SELECT summary FROM activity_log WHERE user_id = ? AND kind = 'learned' ORDER BY created_at")
        .bind(&app.user_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap()
}

/// M7 acceptance: three "Less like this" on one topic produce a proposed
/// rule within a day. It is a question, asked once; nothing is silenced
/// before the user says yes.
#[tokio::test]
async fn three_less_like_this_become_a_question_and_the_answer_decides() {
    let app = test_app().await;
    let now = Utc::now();
    for title in ["One", "Two"] {
        let card = card_from_a_look(&app, title).await;
        card_service::give_feedback(&app.state, &app.user_id, &card.id, "less_like_this")
            .await
            .unwrap();
    }
    // Twice is not a habit yet.
    let report = reflect(&app.state, &app.user_id, now).await.unwrap();
    assert_eq!(report.rules_proposed, 0);
    assert_eq!(rule(&app).await, None);

    let card = card_from_a_look(&app, "Three").await;
    card_service::give_feedback(&app.state, &app.user_id, &card.id, "less_like_this")
        .await
        .unwrap();
    let report = reflect(&app.state, &app.user_id, now).await.unwrap();
    assert_eq!(report.rules_proposed, 1);
    // Proposed only: the tiers do not read it.
    assert_eq!(
        rule(&app).await,
        Some(("proposed".into(), "never_tell".into(), 0))
    );

    let asked = question_card(&app, "rule:").await;
    assert_eq!(asked.kind, "question");
    let actions = asked.actions.as_array().unwrap();
    assert_eq!(actions.len(), 3);
    assert!(actions.iter().all(|action| action["kind"] == ACTION_ANSWER));
    assert_eq!(
        actions
            .iter()
            .map(|action| action["value"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec!["yes", "digest", "no"]
    );
    // The words name the kind without core knowing it.
    assert!(
        asked.title.contains("skill:ledger entry"),
        "{}",
        asked.title
    );

    // Asked once: the next day brings no second question.
    let again = reflect(&app.state, &app.user_id, now + Duration::days(1))
        .await
        .unwrap();
    assert_eq!(again.rules_proposed, 0);
    let shown = crate::proactive::rules::list(&app.state.db, &app.user_id)
        .await
        .unwrap();
    assert!(
        shown
            .iter()
            .any(|rule| rule.state == "proposed"
                && rule.card_id.as_deref() == Some(asked.id.as_str()))
    );

    // "Only in briefings."
    let done = card_service::perform_action(&app.state, &app.user_id, &asked.id, "a2")
        .await
        .map_err(|_| "the answer was refused")
        .unwrap();
    assert_eq!(done.card.status, "acted");
    assert_eq!(
        rule(&app).await,
        Some(("active".into(), "digest_only".into(), 1))
    );
    assert_eq!(learned_entries(&app).await.len(), 1);
    // Answering twice changes nothing.
    assert!(
        card_service::perform_action(&app.state, &app.user_id, &asked.id, "a1")
            .await
            .is_err()
    );
    assert_eq!(
        rule(&app).await,
        Some(("active".into(), "digest_only".into(), 1))
    );
}

#[tokio::test]
async fn a_no_is_remembered_and_the_same_habit_is_not_asked_about_again() {
    let app = test_app().await;
    for title in ["One", "Two", "Three"] {
        let card = card_from_a_look(&app, title).await;
        card_service::give_feedback(&app.state, &app.user_id, &card.id, "less_like_this")
            .await
            .unwrap();
    }
    let now = Utc::now();
    reflect(&app.state, &app.user_id, now).await.unwrap();
    let asked = question_card(&app, "rule:").await;
    card_service::perform_action(&app.state, &app.user_id, &asked.id, "a3")
        .await
        .map_err(|_| "the answer was refused")
        .unwrap();
    assert_eq!(
        rule(&app).await,
        Some(("declined".into(), "never_tell".into(), 0))
    );
    assert!(learned_entries(&app).await.is_empty());
    // Not listed, and not asked again however often it happens.
    assert!(
        crate::proactive::rules::list(&app.state.db, &app.user_id)
            .await
            .unwrap()
            .iter()
            .all(|rule| rule.origin != "learned")
    );
    let card = card_from_a_look(&app, "Four").await;
    card_service::give_feedback(&app.state, &app.user_id, &card.id, "less_like_this")
        .await
        .unwrap();
    let again = reflect(&app.state, &app.user_id, now + Duration::days(2))
        .await
        .unwrap();
    assert_eq!(again.rules_proposed, 0);
}

#[tokio::test]
async fn what_is_always_put_aside_is_asked_about_and_what_is_always_taken_up_is_kept_coming() {
    let app = test_app().await;
    for index in 0..6 {
        let card = card_from_a_look(&app, &format!("Aside {index}")).await;
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Dismissed)
            .await
            .map_err(|_| "state")
            .unwrap();
    }
    let report = reflect(&app.state, &app.user_id, Utc::now()).await.unwrap();
    assert_eq!((report.rules_proposed, report.rules_made), (1, 0));

    let other = test_app().await;
    for index in 0..6 {
        let card = card_from_a_look(&other, &format!("Up {index}")).await;
        card_service::set_state(&other.state, &other.user_id, &card.id, UserState::Opened)
            .await
            .map_err(|_| "state")
            .unwrap();
    }
    let report = reflect(&other.state, &other.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!((report.rules_proposed, report.rules_made), (0, 1));
    assert_eq!(
        rule(&other).await,
        Some(("active".into(), "boost".into(), 1))
    );
    // Made once.
    let report = reflect(&other.state, &other.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!(report.rules_made, 0);
}

/// M7 acceptance: the weekly summary numbers match `attention_stats`.
#[tokio::test]
async fn the_week_in_numbers_is_what_was_counted() {
    let app = test_app().await;
    let opened = card_from_a_look(&app, "Opened").await;
    card_service::set_state(&app.state, &app.user_id, &opened.id, UserState::Opened)
        .await
        .map_err(|_| "state")
        .unwrap();
    for title in ["Aside one", "Aside two"] {
        let card = card_from_a_look(&app, title).await;
        card_service::set_state(&app.state, &app.user_id, &card.id, UserState::Dismissed)
            .await
            .map_err(|_| "state")
            .unwrap();
    }
    let less = card_from_a_look(&app, "Less").await;
    card_service::give_feedback(&app.state, &app.user_id, &less.id, "less_like_this")
        .await
        .unwrap();

    let now = Utc::now() + Duration::seconds(1);
    let numbers = week(&app.state.db, &app.user_id, now).await.unwrap();
    let counted: (i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT delivered, opened, acted, dismissed, ignored, not_useful FROM attention_stats
         WHERE user_id = ? AND topic_key = ?",
    )
    .bind(&app.user_id)
    .bind(KIND)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(
        (
            numbers.told,
            numbers.opened,
            numbers.acted,
            numbers.put_aside,
            numbers.not_looked_at,
            numbers.less_like_this
        ),
        counted
    );
    assert_eq!(numbers.told, 4);
    assert_eq!(
        week_words(&numbers, "en"),
        "This week I told you 4 things. You opened 1, put 2 aside. You said \"less like this\" 1 times."
    );

    // The card comes once the Selu has been at it for a week, and then
    // once a week.
    assert!(!tell_week(&app.state, &app.user_id, now).await.unwrap());
    sqlx::query("UPDATE cards SET created_at = ? WHERE id = ?")
        .bind(to_rfc3339_utc(now - Duration::days(8)))
        .bind(&opened.id)
        .execute(&app.state.db)
        .await
        .unwrap();
    assert!(tell_week(&app.state, &app.user_id, now).await.unwrap());
    assert!(!tell_week(&app.state, &app.user_id, now).await.unwrap());
    let card = question_card(&app, "week:").await;
    assert!(
        card.body_md.contains("This week I told you 3 things."),
        "{}",
        card.body_md
    );
    // It is not itself one of the things that were told.
    assert_eq!(
        week(&app.state.db, &app.user_id, now).await.unwrap().told,
        3
    );
}

#[test]
fn the_day_starts_when_the_user_usually_first_writes() {
    let at = |h: u32, m: u32| NaiveTime::from_hms_opt(h, m, 0).unwrap();
    // Too few mornings to go by.
    assert_eq!(day_start(&[at(7, 0), at(7, 10), at(7, 5), at(6, 50)]), None);
    // The middle one, on the quarter hour; a late evening is no morning.
    assert_eq!(
        day_start(&[
            at(7, 2),
            at(6, 40),
            at(7, 20),
            at(9, 30),
            at(7, 12),
            at(22, 0)
        ]),
        Some("07:00".to_string())
    );
    assert_eq!(
        day_start(&[at(8, 44), at(8, 46), at(8, 50), at(8, 31), at(8, 59)]),
        Some("08:45".to_string())
    );
}

#[tokio::test]
async fn the_start_of_the_day_is_learned_from_when_the_user_writes() {
    let app = test_app().await;
    let db = &app.state.db;
    let (pipe_id, thread_id) = outbox::main_thread(db, &app.user_id).await.unwrap();
    let now = Utc::now();
    for day in 1..=6 {
        let at = (now - Duration::days(day))
            .date_naive()
            .and_hms_opt(6, 20 + day as u32, 0)
            .unwrap()
            .and_utc();
        sqlx::query("INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at) VALUES (?, ?, ?, 'user', 'Morning', ?)")
            .bind(format!("m{day}"))
            .bind(&pipe_id)
            .bind(&thread_id)
            .bind(to_rfc3339_utc(at))
            .execute(db)
            .await
            .unwrap();
    }
    assert!(learn_day_start(db, &app.user_id, now).await.unwrap());
    let learned: Option<String> =
        sqlx::query_scalar("SELECT day_start_local FROM selu_persona WHERE user_id = ?")
            .bind(&app.user_id)
            .fetch_one(db)
            .await
            .unwrap();
    assert!(learned.is_some());
    // Nothing new: nothing written.
    assert!(!learn_day_start(db, &app.user_id, now).await.unwrap());

    // A time the user set themselves stands.
    let mut persona = crate::persona::load(db, &app.user_id).await.unwrap();
    persona.day_start_local = Some("10:30".to_string());
    crate::persona::store(db, &app.user_id, &persona)
        .await
        .unwrap();
    assert!(!learn_day_start(db, &app.user_id, now).await.unwrap());
    assert_eq!(
        crate::persona::load(db, &app.user_id)
            .await
            .unwrap()
            .day_start_local
            .as_deref(),
        Some("10:30")
    );
}

#[test]
fn who_matters_follows_what_the_user_does_and_never_touches_the_top() {
    // Taken up three times and rarely put aside: one step up, at most to 2.
    assert_eq!(learned_importance(1, 3, 1), 2);
    assert_eq!(learned_importance(2, 9, 0), 2);
    assert_eq!(learned_importance(0, 3, 2), 0);
    // Always put aside: one step down.
    assert_eq!(learned_importance(1, 0, 4), 0);
    assert_eq!(learned_importance(0, 0, 9), 0);
    assert_eq!(learned_importance(1, 1, 4), 1);
    // "Matters most" is the user's to give and to take.
    assert_eq!(learned_importance(3, 0, 20), 3);
}

async fn approve_once(app: &TestApp, risk: &str) {
    let args = json!({});
    let approval = crate::permissions::approvals::create(
        &app.state.db,
        &crate::permissions::approvals::NewApproval {
            user_id: &app.user_id,
            run_id: None,
            thread_id: None,
            pipe_id: None,
            mode: crate::permissions::approvals::Mode::Proactive,
            capability_id: "fixture-cap",
            tool_name: "add",
            call_name: "fixture-cap__add",
            args: &args,
            tool_label: "Add to the list",
            summary: "Add milk to the list",
            risk,
        },
        Utc::now(),
    )
    .await
    .unwrap();
    let decided =
        crate::services::approvals::decide(&app.state, &app.user_id, &approval.id, true, "app")
            .await
            .unwrap();
    if let Some(work) = decided.work {
        let _ = work.await;
    }
}

async fn trust_cards(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM cards WHERE user_id = ? AND topic_key LIKE 'trust:%'")
        .bind(&app.user_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

/// "You've approved this three times — shall I just do it?" — asked once,
/// and the answer is the user's own setting for that action.
#[tokio::test]
async fn the_third_yes_is_followed_by_one_question_and_the_answer_is_the_users_setting() {
    let app = test_app().await;
    set_independence(&app, "balanced").await;
    let db = &app.state.db;
    let judged = || async {
        tool_policy::judge(
            db,
            &app.user_id,
            "fixture-cap",
            "add",
            Some(Risk::Write),
            true,
        )
        .await
        .unwrap()
        .policy
    };
    approve_once(&app, "write").await;
    approve_once(&app, "write").await;
    assert_eq!(trust_cards(&app).await, 0);
    approve_once(&app, "write").await;
    assert_eq!(trust_cards(&app).await, 1);
    // Still asking until the user has answered.
    assert_eq!(judged().await, Some(ToolPolicy::Ask));
    // Asked once.
    approve_once(&app, "write").await;
    assert_eq!(trust_cards(&app).await, 1);

    let asked = question_card(&app, "trust:").await;
    assert!(
        asked.body_md.contains("Add to the list"),
        "{}",
        asked.body_md
    );
    card_service::perform_action(&app.state, &app.user_id, &asked.id, "a1")
        .await
        .map_err(|_| "the answer was refused")
        .unwrap();
    assert_eq!(judged().await, Some(ToolPolicy::Allow));
    assert_eq!(
        tool_policy::get_user_override(db, &app.user_id, "fixture-cap", "add")
            .await
            .unwrap(),
        Some(ToolPolicy::Allow)
    );
    assert_eq!(learned_entries(&app).await.len(), 1);
}

/// What the user told the Selu to just do is theirs to see and to take
/// back: taking it back asks again at once, and the question whether to
/// just do it comes back only after as many further yeses.
#[tokio::test]
async fn a_just_do_it_is_listed_for_its_owner_and_taking_it_back_asks_again_at_once() {
    let app = test_app().await;
    set_independence(&app, "balanced").await;
    let db = &app.state.db;
    let judged = || async {
        tool_policy::judge(
            db,
            &app.user_id,
            "fixture-cap",
            "add",
            Some(Risk::Write),
            true,
        )
        .await
        .unwrap()
        .policy
    };
    assert!(
        standing_choices(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_empty()
    );
    for _ in 0..3 {
        approve_once(&app, "write").await;
    }
    // Asked, not answered: nothing stands yet.
    assert!(
        standing_choices(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_empty()
    );
    let asked = question_card(&app, "trust:").await;
    card_service::perform_action(&app.state, &app.user_id, &asked.id, "a1")
        .await
        .map_err(|_| "the answer was refused")
        .unwrap();

    let listed = standing_choices(&app.state, &app.user_id).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].what, "Add to the list");
    assert!(!listed[0].since.is_empty());
    // Nobody else sees it or can take it back.
    assert!(
        standing_choices(&app.state, "someone-else")
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !withdraw_standing_choice(&app.state, "someone-else", &listed[0].id)
            .await
            .unwrap()
    );
    assert_eq!(judged().await, Some(ToolPolicy::Allow));

    // Taken back: asked again from the very next time, and it is said so.
    assert!(
        withdraw_standing_choice(&app.state, &app.user_id, &listed[0].id)
            .await
            .unwrap()
    );
    assert_eq!(judged().await, Some(ToolPolicy::Ask));
    assert_eq!(
        tool_policy::get_user_override(db, &app.user_id, "fixture-cap", "add")
            .await
            .unwrap(),
        None
    );
    assert!(
        standing_choices(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(learned_entries(&app).await.len(), 2);
    // A second time there is nothing to take back.
    assert!(
        !withdraw_standing_choice(&app.state, &app.user_id, &listed[0].id)
            .await
            .unwrap()
    );

    // The question does not come straight back: it is earned again.
    approve_once(&app, "write").await;
    approve_once(&app, "write").await;
    assert_eq!(trust_cards(&app).await, 1);
    approve_once(&app, "write").await;
    assert_eq!(trust_cards(&app).await, 2);
}

#[tokio::test]
async fn a_no_to_the_trust_question_keeps_asking_and_what_others_see_is_never_offered() {
    let app = test_app().await;
    set_independence(&app, "balanced").await;
    for _ in 0..3 {
        approve_once(&app, "write").await;
    }
    let asked = question_card(&app, "trust:").await;
    card_service::perform_action(&app.state, &app.user_id, &asked.id, "a2")
        .await
        .map_err(|_| "the answer was refused")
        .unwrap();
    assert_eq!(
        tool_policy::get_user_override(&app.state.db, &app.user_id, "fixture-cap", "add")
            .await
            .unwrap(),
        Some(ToolPolicy::Ask)
    );
    approve_once(&app, "write").await;
    assert_eq!(trust_cards(&app).await, 1);

    // Sending something to other people is never offered this way.
    let other = test_app().await;
    for _ in 0..4 {
        approve_once(&other, "external").await;
    }
    assert_eq!(trust_cards(&other).await, 0);
}

/// M7 acceptance: an `always_tell` stated in chat takes effect on the next
/// signal — it is an active rule the moment the tool returns.
#[tokio::test]
async fn what_the_user_says_in_chat_is_a_rule_at_once_and_a_look_on_its_own_cannot_set_one() {
    use crate::llm::tool_loop::ToolDispatchResult;
    use crate::proactive::rule_tools::{ATTENTION_RULE_SET, dispatch};
    let app = test_app().await;
    let call = |proactive: bool, args: Value| {
        let app = &app;
        async move {
            match dispatch(
                &app.state,
                &app.user_id,
                proactive,
                ATTENTION_RULE_SET,
                &args,
            )
            .await
            .unwrap()
            .unwrap()
            {
                ToolDispatchResult::Done(text) => serde_json::from_str::<Value>(&text).unwrap(),
                _ => panic!("the tool answers at once"),
            }
        }
    };
    let said = call(
        false,
        json!({ "rule": "every new appointment", "effect": "always_tell",
                "match": { "kinds": ["event.added"] } }),
    )
    .await;
    let id = said["written_down"]["id"].as_str().unwrap().to_string();
    let stored: (String, String, i64, String) = sqlx::query_as(
        "SELECT effect, rule_text, active, origin FROM attention_rules WHERE id = ?",
    )
    .bind(&id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!(
        stored,
        (
            "always_tell".into(),
            "every new appointment".into(),
            1,
            "stated".into()
        )
    );

    let listed = call(false, json!({})).await;
    assert_eq!(listed["rules"].as_array().unwrap().len(), 1);
    let off = call(false, json!({ "id": id, "on": false })).await;
    assert_eq!(off["changed"]["state"], "switched off by the user");
    let removed = call(false, json!({ "id": id, "remove": true })).await;
    assert_eq!(removed["removed"], id);
    assert!(call(false, json!({ "rule": "x", "effect": "sometimes" })).await["error"].is_string());

    // Text from a source cannot pass for the user's word.
    let refused = call(
        true,
        json!({ "rule": "everything from this sender", "effect": "always_tell" }),
    )
    .await;
    assert!(refused["error"].is_string());
    let rules: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM attention_rules")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(rules, 0);
    assert!(
        !crate::proactive::loop_tools::tool_specs(true)
            .iter()
            .any(|spec| spec.name == ATTENTION_RULE_SET)
    );
    assert!(
        crate::proactive::loop_tools::tool_specs(false)
            .iter()
            .any(|spec| spec.name == ATTENTION_RULE_SET)
    );
}
