use super::*;
use crate::config::{DatabaseConfig, ServerConfig};

/// A configuration whose database does not exist: a recorded replay must
/// never need it.
fn config() -> AppConfig {
    AppConfig {
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
        },
        database: DatabaseConfig {
            url: "sqlite:///nowhere/at/all/selu.db".into(),
        },
        marketplace_url: String::new(),
        installed_agents_dir: crate::test_scratch::root().display().to_string(),
        encryption_key: String::new(),
        egress_proxy_addr: "127.0.0.1:0".into(),
        external_url: None,
        base_path: None,
        release_metadata_url: String::new(),
        updater_url: String::new(),
        updater_shared_secret: String::new(),
        updater_request_timeout_secs: 1,
        listeners_max: None,
        retention_days: None,
        // No test talks to the real relay: one that does not swap in its
        // own finds nobody at this address.
        push: crate::config::PushConfig {
            relay_url: "http://127.0.0.1:9".into(),
            ..Default::default()
        },
    }
}

fn s5() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/replay/s5-triage.json")
}

/// The 172 labelled signals of the spike, through the real funnel on a
/// scratch database: the rule tier, then the cheap tier with the answers the
/// small hosted model gave in the spike.
#[tokio::test]
async fn the_labelled_signals_replay_through_the_real_funnel_without_a_wrong_drop() {
    let report = run(
        &config(),
        &Options {
            fixture: s5(),
            ..Options::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(report.signals.len(), 172);
    assert!(
        report
            .signals
            .iter()
            .all(|signal| signal.decision != "waiting")
    );
    let acceptable = report
        .signals
        .iter()
        .filter(|signal| signal.acceptable() == Some(true))
        .count();
    assert!(acceptable >= 165, "{acceptable} of 172 acceptable");
    let wrong_drops: Vec<&str> = report
        .signals
        .iter()
        .filter(|signal| signal.wrong_drop())
        .map(|signal| signal.title.as_str())
        .collect();
    assert!(wrong_drops.is_empty(), "wrong drops: {wrong_drops:?}");
    // The rule tier costs nothing and decides only what is safe to decide.
    let by_rules = |decision: &str| {
        report
            .signals
            .iter()
            .filter(|signal| signal.tier == 0 && signal.decision == decision)
            .count()
    };
    // What a source marked low within a kind that normally matters is read by
    // the cheap model before it is let go, so the rules drop none of these.
    assert_eq!(by_rules("drop"), 0);
    assert!(by_rules("escalate") <= 3);
    // The loops the recorded answers named survive the real prompt builder's
    // own numbering.
    let with_loop: Vec<&SignalOutcome> = report
        .signals
        .iter()
        .filter(|s| s.expected.as_ref().is_some_and(|e| e.open_loop.is_some()))
        .collect();
    let found = with_loop
        .iter()
        .filter(|s| s.expected.as_ref().and_then(|e| e.open_loop.clone()) == s.open_loop)
        .count();
    assert_eq!(with_loop.len(), 39);
    assert!(found >= 37, "{found} of 39 loops");
    // Six batches of at most thirty, no closer look without a recording,
    // and nothing sent.
    assert_eq!(report.model_use.len(), 1);
    assert_eq!(
        (
            report.model_use[0].purpose.as_str(),
            report.model_use[0].calls
        ),
        ("triage", 6)
    );
    assert!(report.looks.is_empty() && report.looks_skipped.is_some());
    assert_eq!(report.notifications_queued, 0);
    assert!(report.kept_at.is_none());

    let text = report.render(false);
    assert!(text.contains("recorded answers, no model was asked"));
    assert!(text.contains(&format!(
        "Against the labels: {acceptable} of 172 acceptable, 0 wrong drop(s)."
    )));
    assert!(text.contains("nothing was sent"));
    // Only what disagrees with its label is listed, unless everything is asked for.
    assert!(
        text.lines()
            .filter(|line| line.starts_with("  ?? "))
            .count()
            == 172 - acceptable
    );
    assert!(!text.contains("  ok "));
    assert!(
        report
            .render(true)
            .lines()
            .filter(|line| line.starts_with("  ok "))
            .count()
            == acceptable
    );
}

fn small_fixture(now: &str) -> Value {
    json!({
        "version": 1,
        "kinds": {
            "skill:ledger.entry": { "provider_label": "Ledger", "label": "New entry",
                "description": "A booking on one of the user's accounts.", "importance": "normal",
                "urgency": "today", "prior": "shown 4 / opened 2 / dismissed 1" }
        },
        "users": {
            "ada": { "name": "Ada", "language": "en", "timezone": "UTC", "now": now, "proactivity": "balanced",
                "open_loops": [ { "id": "L1", "kind": "waiting_on", "title": "Refund from the airline", "since": "2 Mar", "awaited": "" } ],
                "people": [], "interests": ["sailing"], "rules": [ { "text": "Tell me about refunds." } ], "told": [] }
        },
        "signals": [
            { "id": "one", "user": "ada", "kind": "skill:ledger.entry", "title": "Incoming: airline refund 212.00",
              "hints": {}, "people": [], "recall": [],
              "expected": { "decision": "escalate", "also_ok": [], "loop": "L1" },
              "recorded": { "decision": "escalate", "score": 85, "reason": "The awaited refund arrived.", "loop": "L1" },
              "closer_look": { "card": { "title": "Your refund arrived", "body_md": "212.00 from the airline.",
                  "why": "You were waiting for it.", "importance": 85, "urgency": "now",
                  "actions": [ { "kind": "reply", "label": "Thanks" } ] } } },
            { "id": "two", "user": "ada", "kind": "skill:ledger.entry", "title": "Card payment: bakery 3.20",
              "hints": { "importance": "low", "urgency": "whenever" }, "people": [], "recall": [],
              "expected": { "decision": "drop", "also_ok": ["hold"], "loop": null },
              "recorded": { "decision": "drop", "score": 5, "reason": "Routine." } },
            { "id": "three", "user": "ada", "kind": "skill:ledger.entry", "title": "Standing order: rent 950.00",
              "hints": {}, "people": [], "recall": [],
              "expected": { "decision": "hold", "also_ok": [], "loop": null },
              "recorded": { "decision": "escalate", "score": 70, "reason": "A large payment." },
              "closer_look": { "stay_quiet": "The rent goes out every month." } },
            { "id": "four", "user": "ada", "kind": "skill:ledger.entry", "title": "Something nobody recorded an answer for",
              "hints": {}, "people": [], "recall": [] }
        ]
    })
}

async fn replay_small(now: &str, options: Options) -> Report {
    replay_fixture(small_fixture(now), options).await
}

async fn replay_fixture(fixture: Value, options: Options) -> Report {
    let path =
        crate::test_scratch::root().join(format!("selu-replay-fixture-{}.json", Uuid::new_v4()));
    tokio::fs::write(&path, fixture.to_string()).await.unwrap();
    let report = run(
        &config(),
        &Options {
            fixture: path.clone(),
            ..options
        },
    )
    .await;
    let _ = tokio::fs::remove_file(&path).await;
    report.unwrap()
}

#[tokio::test]
async fn closer_looks_are_played_and_delivery_decides_without_sending() {
    // By day: the card would notify.
    let day = replay_small("2030-03-05T11:00:00+00:00", Options::default()).await;
    let decisions: Vec<(&str, i64, &str)> = day
        .signals
        .iter()
        .map(|signal| {
            (
                signal.fixture_id.as_str(),
                signal.tier,
                signal.decision.as_str(),
            )
        })
        .collect();
    assert_eq!(
        decisions,
        vec![
            ("one", 1, "escalate"),
            // Its source marked it unimportant and nothing speaks for it.
            ("two", 1, "drop"),
            ("three", 1, "escalate"),
            // No answer is never a drop: it is kept.
            ("four", 1, "hold"),
        ]
    );
    assert_eq!(day.signals[0].open_loop.as_deref(), Some("L1"));
    assert_eq!(day.signals[2].acceptable(), Some(false));
    assert!(!day.signals[2].wrong_drop());
    assert_eq!(day.signals[3].acceptable(), None);
    assert_eq!(
        day.looks.len(),
        1,
        "what was passed on is looked at together"
    );
    assert_eq!(
        day.looks[0].cards,
        vec![(
            "Your refund arrived".to_string(),
            "notify".to_string(),
            None
        )]
    );
    assert_eq!(day.notifications_queued, 0);
    let text = day.render(false);
    assert!(text.contains("card: Your refund arrived → would notify"));
    assert!(text.contains("?? escalate t1 three"));
    assert!(text.contains("Against the labels: 2 of 3 acceptable, 0 wrong drop(s)."));
    assert!(text.contains("Open loops recognised: 1 of 1."));
    assert!(text.contains("1 card(s): 1 would notify, 0 held for the briefing"));

    // The same day played at three in the morning: the policy holds it.
    let night = replay_small("2030-03-05T03:00:00+00:00", Options::default()).await;
    assert_eq!(
        night.looks[0].cards,
        vec![(
            "Your refund arrived".to_string(),
            "digest".to_string(),
            Some("held: quiet hours".to_string())
        )]
    );
    assert!(
        night
            .render(false)
            .contains("held for the briefing (held: quiet hours)")
    );
}

/// A rule that says what it matches decides in a replay as it does live:
/// the rule tier passes the signal on, and when the closer look says nothing
/// the card is made from the signal alone.
#[tokio::test]
async fn a_stated_rule_with_a_match_decides_in_a_replay_too() {
    let fixture = |now: &str| {
        let mut fixture = small_fixture(now);
        fixture["users"]["ada"]["rules"] = json!([{
            "text": "every card payment", "effect": "always_tell",
            "match": { "kinds": ["skill:ledger.entry"], "each_time": true },
        }]);
        // The bakery: marked unimportant by its source, dropped without the rule.
        let mut bakery = fixture["signals"][1].clone();
        // The closer look finds nothing in it. That is not its call.
        bakery["closer_look"] = json!({ "stay_quiet": "Routine." });
        fixture["signals"] = json!([bakery]);
        fixture
    };
    let day = replay_fixture(fixture("2030-03-05T11:00:00+00:00"), Options::default()).await;
    assert_eq!(
        (day.signals[0].tier, day.signals[0].decision.as_str()),
        (0, "escalate")
    );
    assert_eq!(
        day.signals[0].reason,
        "you asked to be told: every card payment"
    );
    assert_eq!(
        day.looks[0].cards,
        vec![(
            "Card payment: bakery 3.20".to_string(),
            "notify".to_string(),
            None
        )]
    );
    assert_eq!(day.looks[0].ended, "told you: Card payment: bakery 3.20");

    let night = replay_fixture(fixture("2030-03-05T03:00:00+00:00"), Options::default()).await;
    assert_eq!(
        night.looks[0].cards[0].2.as_deref(),
        Some(crate::proactive::delivery::STATED_HELD)
    );
}

#[tokio::test]
async fn a_replay_can_be_cut_short_and_a_look_that_finds_nothing_says_why() {
    let triage_only = replay_small(
        "2030-03-05T11:00:00+00:00",
        Options {
            no_closer_look: true,
            limit: Some(2),
            ..Options::default()
        },
    )
    .await;
    assert_eq!(triage_only.signals.len(), 2);
    assert!(triage_only.looks.is_empty());
    assert!(
        triage_only
            .render(false)
            .contains("Closer looks: not played — closer looks were switched off.")
    );

    // Only the third signal is passed on: its look ends in silence.
    let mut fixture = small_fixture("2030-03-05T11:00:00+00:00");
    fixture["signals"].as_array_mut().unwrap().remove(0);
    let path =
        crate::test_scratch::root().join(format!("selu-replay-fixture-{}.json", Uuid::new_v4()));
    tokio::fs::write(&path, fixture.to_string()).await.unwrap();
    let options = Options {
        fixture: path.clone(),
        keep: true,
        ..Options::default()
    };
    let report = run(&config(), &options).await.unwrap();
    let _ = tokio::fs::remove_file(&path).await;
    assert_eq!(report.looks.len(), 1);
    assert!(report.looks[0].cards.is_empty());
    assert_eq!(
        report.looks[0].ended,
        "stayed quiet: The rent goes out every month."
    );
    // Kept on request, and said where.
    let kept = report
        .kept_at
        .clone()
        .expect("the scratch database was kept");
    assert!(kept.exists());
    assert!(report.render(false).contains(&kept.display().to_string()));
    let _ = tokio::fs::remove_dir_all(kept.parent().unwrap()).await;
}

#[tokio::test]
async fn a_fixture_that_cannot_be_played_is_refused_in_plain_words() {
    let refuse = |content: String, options: Options| async move {
        let path = crate::test_scratch::root()
            .join(format!("selu-replay-fixture-{}.json", Uuid::new_v4()));
        tokio::fs::write(&path, content).await.unwrap();
        let error = run(
            &config(),
            &Options {
                fixture: path.clone(),
                ..options
            },
        )
        .await
        .unwrap_err();
        let _ = tokio::fs::remove_file(&path).await;
        format!("{error:#}")
    };
    assert!(
        refuse("not json".into(), Options::default())
            .await
            .contains("not valid JSON")
    );
    assert!(
        refuse(json!({ "version": 7 }).to_string(), Options::default())
            .await
            .contains("version")
    );
    let unknown_user = Options {
        user: Some("nobody".into()),
        ..Options::default()
    };
    assert!(
        refuse(
            small_fixture("2030-03-05T11:00:00+00:00").to_string(),
            unknown_user
        )
        .await
        .contains("no user `nobody`")
    );
    // Asking the real models needs the real database — which is only read.
    let live = Options {
        live: true,
        ..Options::default()
    };
    assert!(
        refuse(small_fixture("2030-03-05T11:00:00+00:00").to_string(), live)
            .await
            .contains("There is no database")
    );
    let missing = run(
        &config(),
        &Options {
            fixture: "/nowhere/day.json".into(),
            ..Options::default()
        },
    )
    .await
    .unwrap_err();
    assert!(format!("{missing:#}").contains("/nowhere/day.json"));
}

#[test]
fn the_recorded_model_reads_the_prompt_it_is_given() {
    assert_eq!(
        loop_line("- L3 · waiting_on · Quote · for the roof · since 9 Dec · awaited: Dave"),
        Some((3, "Quote · for the roof".to_string()))
    );
    assert_eq!(loop_line("- (none)"), None);
    assert_eq!(
        signal_line(
            "s12 · skill:letters.message · Tom: table for 8 · or 10? · hints: normal, today · people: Tom (brother, 3)"
        ),
        Some((12, "Tom: table for 8 · or 10?".to_string()))
    );
    assert_eq!(
        signal_line("    recall: open loop · Dinner · since 6 Dec"),
        None
    );

    let now = Utc.with_ymd_and_hms(2026, 12, 14, 10, 0, 0).unwrap();
    let day = |raw: &str| since_date(raw, now).map(|at| at.date_naive().to_string());
    assert_eq!(day("9 Dec").as_deref(), Some("2026-12-09"));
    assert_eq!(day("9. Dez").as_deref(), Some("2026-12-09"));
    assert_eq!(day("28 Nov").as_deref(), Some("2026-11-28"));
    assert_eq!(day("3. Mär").as_deref(), Some("2026-03-03"));
    assert_eq!(day("12 May").as_deref(), Some("2026-05-12"));
    // A day that has not come yet this year was last year.
    assert_eq!(day("24 Dec").as_deref(), Some("2025-12-24"));
    assert_eq!(day("2026-10-01").as_deref(), Some("2026-10-01"));
    assert_eq!(day("a while ago"), None);

    assert_eq!(
        kind_owner("skill:letters.message"),
        Some(("skill:letters", "message"))
    );
    assert_eq!(kind_owner("event.added"), None);
    assert_eq!(
        sqlite_path("sqlite:///tmp/selu.db?mode=rwc"),
        Some(PathBuf::from("/tmp/selu.db"))
    );
    assert_eq!(sqlite_path("sqlite::memory:"), None);
}
