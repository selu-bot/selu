//! The Selu's own watches, end to end: added in a chat, only suggested in a
//! run the Selu started itself, listed with who added them, and removed.

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::proactive::loop_tools;
use crate::proactive::test_support::{TestApp, test_app};
use crate::providers::core::fetch::tests::{Page, StandInSite};
use crate::providers::core::{self, feed};
use crate::providers::watch;

async fn call(app: &TestApp, proactive: bool, name: &str, args: Value) -> Value {
    // Through the same door the engine uses for the Selu's notebook tools.
    assert!(loop_tools::is_loop_tool(name));
    let result = loop_tools::dispatch(&app.state, &app.user_id, "thread-1", proactive, name, &args)
        .await
        .expect("one of the notebook tools")
        .unwrap();
    match result {
        ToolDispatchResult::Done(text) => serde_json::from_str(&text).unwrap(),
        _ => panic!("the tool did not finish"),
    }
}

/// The row of "What I watch" for one source.
async fn listed(app: &TestApp, source_id: &str) -> Option<Value> {
    let list = watching::list(&app.state.db, &app.user_id, Utc::now())
        .await
        .unwrap();
    list["watching"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|group| group["items"].as_array().unwrap().clone())
        .find(|item| item["id"] == source_id)
}

async fn tick(app: &TestApp) {
    watch::reconcile(&app.state).await.unwrap();
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, Utc::now())
        .await
        .unwrap();
}

#[tokio::test]
async fn both_tools_are_offered_in_a_chat_and_in_a_look_of_its_own() {
    for proactive in [false, true] {
        let names: Vec<String> = loop_tools::tool_specs(proactive)
            .into_iter()
            .map(|spec| spec.name)
            .collect();
        assert!(names.contains(&WATCH_ADD.to_string()));
        assert!(names.contains(&WATCH_REMOVE.to_string()));
    }
}

#[tokio::test]
async fn a_page_the_selu_adds_in_a_chat_is_watched_listed_as_added_by_the_selu_and_can_be_removed()
{
    let app = test_app().await;
    let site = StandInSite::start().await;
    site.serve(
        "/tickets",
        Page::html("<title>Summer concert</title><p>Tickets are not on sale yet.</p>"),
    )
    .await;
    let url = site.url("/tickets");

    let added = call(
        &app,
        false,
        WATCH_ADD,
        json!({ "url": url, "reason": "because you want to know when the tickets go on sale", "pace": "fast" }),
    )
    .await;
    assert_eq!(added["watching"]["kind"], "page");
    assert_eq!(added["watching"]["name"], "Summer concert");
    assert_eq!(added["watching"]["state"], "watched");
    assert_eq!(added["pace"], "fast");
    let id = added["watching"]["id"].as_str().unwrap().to_string();

    let (created_by, provider_id, enabled): (String, String, bool) =
        sqlx::query_as("SELECT created_by, provider_id, enabled FROM sources WHERE id = ?")
            .bind(&id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(created_by, "selu");
    assert_eq!(provider_id, core::page_provider_id());
    assert!(enabled);

    // In "What I watch": added by the Selu, with why, and removable.
    tick(&app).await;
    let row = listed(&app, &id).await.unwrap();
    assert_eq!(row["added_by"], "selu");
    assert_eq!(row["added_by_selu"], true);
    assert_eq!(row["removable"], true);
    assert_eq!(row["address"], url.as_str());
    assert_eq!(row["state"], "watching");
    assert_eq!(row["pace"], "fast");
    assert_eq!(
        row["reason"],
        "I look more often because you want to know when the tickets go on sale."
    );
    // Fast is the fastest core's declaration allows.
    assert_eq!(row["every_seconds"], 900);

    // It is looked at like anything else, and tells when the text is new.
    let now = Utc::now();
    assert_eq!(
        watch::poll(&app.state, &id, now).await.unwrap(),
        watch::PollReport::default()
    );
    site.serve(
        "/tickets",
        Page::html("<title>Summer concert</title><p>Tickets are on sale now!</p>"),
    )
    .await;
    let report = watch::poll(&app.state, &id, now + Duration::minutes(15))
        .await
        .unwrap();
    assert_eq!(report.new, 1);

    // Adding the same address again adds nothing.
    let again = call(&app, false, WATCH_ADD, json!({ "url": url })).await;
    assert_eq!(again["watching"]["id"], id.as_str());
    let listing = call(&app, false, WATCH_ADD, json!({})).await;
    assert_eq!(listing["pages_and_feeds"].as_array().unwrap().len(), 1);
    assert_eq!(listing["pages_and_feeds"][0]["added_by"], "you");

    // And it can be removed; what was not looked at yet goes with it.
    let removed = call(&app, false, WATCH_REMOVE, json!({ "id": id })).await;
    assert_eq!(removed["removed"], true);
    assert!(listed(&app, &id).await.is_none());
    let waiting: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM signals WHERE status IN ('new', 'escalated')")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(waiting, 0);
    let gone = call(&app, false, WATCH_REMOVE, json!({ "id": id })).await;
    assert_eq!(gone["removed"], false);
}

#[tokio::test]
async fn an_address_that_is_a_feed_is_watched_as_a_feed() {
    let app = test_app().await;
    let site = StandInSite::start().await;
    site.serve("/news.xml", Page::xml(feed::tests::RSS)).await;
    let added = call(
        &app,
        false,
        WATCH_ADD,
        json!({ "url": site.url("/news.xml") }),
    )
    .await;
    assert_eq!(added["watching"]["kind"], "feed");
    assert_eq!(added["watching"]["name"], "Harbour & Tide News");
    assert_eq!(added["pace"], "normal");
    let id = added["watching"]["id"].as_str().unwrap();
    tick(&app).await;
    let row = listed(&app, id).await.unwrap();
    // Without a sentence of its own the Selu says why in the user's language.
    assert_eq!(
        row["reason"],
        "I look more often because you asked me to keep an eye on this."
    );
}

#[tokio::test]
async fn in_a_look_of_its_own_the_selu_only_suggests_and_fetches_nothing() {
    let app = test_app().await;
    let site = StandInSite::start().await;
    site.serve(
        "/firmware",
        Page::html("<title>Firmware</title><p>Version 2.3</p>"),
    )
    .await;
    let url = site.url("/firmware");

    let suggested = call(
        &app,
        true,
        WATCH_ADD,
        json!({ "url": url, "name": "Firmware page" }),
    )
    .await;
    assert!(suggested.get("watching").is_none());
    let id = suggested["suggested"]["id"].as_str().unwrap().to_string();
    assert!(suggested["note"].as_str().unwrap().contains("propose_card"));
    // The address may come from text someone else wrote: nothing went out.
    assert!(site.requests().await.is_empty());

    // Not watched: no pace is asked for it, no poll is due, and the list says so.
    tick(&app).await;
    let needs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM watch_needs")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(needs, 0);
    assert_eq!(
        watch::poll_due(&app.state, Utc::now() + Duration::days(2))
            .await
            .unwrap(),
        0
    );
    let row = listed(&app, &id).await.unwrap();
    assert_eq!(row["state"], "suggested");
    assert_eq!(row["added_by"], "selu");
    assert!(site.requests().await.is_empty());

    // The Selu cannot say yes for the user, and only takes back its own.
    let refused = call(&app, true, WATCH_ADD, json!({ "id": id })).await;
    assert!(refused["error"].as_str().is_some());
    let by_user = core::watches::add(
        &app.state.db,
        &app.user_id,
        &NewWatch {
            url: &site.url("/firmware?mine"),
            name: Some("Mine"),
            kind: None,
            created_by: "user",
            start: false,
        },
    )
    .await
    .unwrap()
    .unwrap();
    let kept = call(&app, true, WATCH_REMOVE, json!({ "id": by_user.watch.id })).await;
    assert_eq!(kept["removed"], false);

    // The user's yes, in a chat: it starts, and is looked at for the first time.
    let started = call(&app, false, WATCH_ADD, json!({ "id": id })).await;
    assert_eq!(started["watching"]["state"], "watched");
    assert_eq!(site.requests().await.len(), 1);
    tick(&app).await;
    assert_eq!(listed(&app, &id).await.unwrap()["state"], "watching");
    assert_eq!(watch::poll_due(&app.state, Utc::now()).await.unwrap(), 1);

    // A suggestion nobody answered is forgotten after a while.
    let stale = call(&app, true, WATCH_ADD, json!({ "url": site.url("/other") })).await;
    let stale_id = stale["suggested"]["id"].as_str().unwrap();
    assert_eq!(
        core::watches::forget_old_suggestions(&app.state.db, Utc::now() + Duration::days(13))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        core::watches::forget_old_suggestions(&app.state.db, Utc::now() + Duration::days(15))
            .await
            .unwrap(),
        2
    );
    assert!(listed(&app, stale_id).await.is_none());
    assert!(listed(&app, &id).await.is_some());
}

#[tokio::test]
async fn an_address_in_the_home_network_is_not_watched() {
    let app = test_app().await;
    for url in [
        "http://192.168.1.1/status",
        "http://localhost:8123/",
        "ftp://example.org/x",
    ] {
        let refused = call(&app, false, WATCH_ADD, json!({ "url": url })).await;
        assert!(refused["error"].as_str().is_some(), "{url}");
    }
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM sources")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn what_the_user_stopped_is_not_started_again_by_adding_it() {
    let app = test_app().await;
    let site = StandInSite::start().await;
    site.serve("/a", Page::html("<title>A</title><p>Some words here</p>"))
        .await;
    let added = call(&app, false, WATCH_ADD, json!({ "url": site.url("/a") })).await;
    let id = added["watching"]["id"].as_str().unwrap().to_string();
    watching::change_source(
        &app.state.db,
        &app.user_id,
        &id,
        watching::SourceChange {
            stopped: Some(true),
            only_on_my_machine: None,
        },
        Utc::now(),
    )
    .await
    .unwrap();
    let again = call(
        &app,
        false,
        WATCH_ADD,
        json!({ "url": site.url("/a"), "pace": "fast" }),
    )
    .await;
    assert_eq!(again["note"], "the user stopped this; it stays stopped");
    tick(&app).await;
    assert_eq!(listed(&app, &id).await.unwrap()["state"], "stopped");
    assert_eq!(
        watch::poll_due(&app.state, Utc::now() + Duration::days(1))
            .await
            .unwrap(),
        0
    );
}

async fn source_rows(app: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM sources")
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn no_thanks_is_remembered_so_the_selu_never_suggests_that_address_again_by_itself() {
    let app = test_app().await;
    let site = StandInSite::start().await;
    site.serve(
        "/tickets",
        Page::html("<title>Tickets</title><p>Not on sale yet</p>"),
    )
    .await;
    let url = site.url("/tickets");

    let suggested = call(&app, true, WATCH_ADD, json!({ "url": url })).await;
    let id = suggested["suggested"]["id"].as_str().unwrap().to_string();
    assert_eq!(listed(&app, &id).await.unwrap()["state"], "suggested");

    // "No thanks": it leaves "What I watch" but is kept.
    assert!(
        core::watches::decline(&app.state.db, &app.user_id, &id, Utc::now())
            .await
            .unwrap()
    );
    assert!(listed(&app, &id).await.is_none());
    assert_eq!(source_rows(&app).await, 1);

    // The Selu comes across the address again, now and much later: it is
    // told the user said no, nothing is suggested, nothing new is stored,
    // and the old row is not forgotten like an unanswered suggestion.
    for days in [0, 30, 400] {
        let later = Utc::now() + Duration::days(days);
        assert_eq!(
            core::watches::forget_old_suggestions(&app.state.db, later)
                .await
                .unwrap(),
            0
        );
        let again = call(
            &app,
            true,
            WATCH_ADD,
            json!({ "url": url, "name": "Tickets again", "reason": "because it might matter" }),
        )
        .await;
        assert!(again.get("suggested").is_none() && again.get("watching").is_none());
        assert_eq!(again["declined"]["id"], id.as_str());
        assert!(
            again["note"]
                .as_str()
                .unwrap()
                .contains("Do not suggest it again")
        );
        assert_eq!(source_rows(&app).await, 1);
        assert!(listed(&app, &id).await.is_none());
    }
    // It knows when it looks at what it has, and cannot say yes for the user.
    let own = call(&app, true, WATCH_ADD, json!({})).await;
    assert_eq!(
        own["pages_and_feeds"][0]["state"],
        "the user said no thanks to this; never suggest it again"
    );
    let refused = call(&app, true, WATCH_ADD, json!({ "id": id })).await;
    assert!(refused["error"].as_str().is_some());
    // A reason to look more often does not bring it back either.
    assert!(
        !watching::add_need(
            &app.state.db,
            &app.user_id,
            &NewNeed {
                source_id: &id,
                pace: Pace::Fast,
                reason: "because it might matter",
                reference: None,
                until: None,
            },
        )
        .await
        .unwrap()
    );
    // Nothing was ever fetched, and nothing is looked at.
    tick(&app).await;
    assert_eq!(
        watch::poll_due(&app.state, Utc::now() + Duration::days(2))
            .await
            .unwrap(),
        0
    );
    assert!(site.requests().await.is_empty());

    // The user asks for it themselves, in a chat: it works, and is an
    // ordinary watch from then on.
    let asked = call(
        &app,
        false,
        WATCH_ADD,
        json!({ "url": url, "reason": "because you want to know when the tickets go on sale" }),
    )
    .await;
    assert_eq!(asked["watching"]["id"], id.as_str());
    assert_eq!(asked["watching"]["state"], "watched");
    assert_eq!(site.requests().await.len(), 1);
    tick(&app).await;
    let row = listed(&app, &id).await.unwrap();
    assert_eq!(row["state"], "watching");
    assert_eq!(watch::poll_due(&app.state, Utc::now()).await.unwrap(), 1);
    assert_eq!(source_rows(&app).await, 1);
}

#[tokio::test]
async fn in_a_chat_taking_a_suggestion_away_is_a_no_thanks_and_a_removed_watch_is_not_suggested_again()
 {
    let app = test_app().await;
    let site = StandInSite::start().await;
    site.serve("/a", Page::html("<title>A</title><p>Some words here</p>"))
        .await;

    // "No, don't" in a chat about something only suggested: kept as declined.
    let suggested = call(&app, true, WATCH_ADD, json!({ "url": site.url("/a") })).await;
    let id = suggested["suggested"]["id"].as_str().unwrap().to_string();
    let removed = call(&app, false, WATCH_REMOVE, json!({ "id": id })).await;
    assert_eq!(removed["removed"], true);
    assert!(listed(&app, &id).await.is_none());
    let again = call(&app, true, WATCH_ADD, json!({ "url": site.url("/a") })).await;
    assert_eq!(again["declined"]["id"], id.as_str());

    // Asked for by its id in a chat, it starts all the same.
    let started = call(&app, false, WATCH_ADD, json!({ "id": id })).await;
    assert_eq!(started["watching"]["state"], "watched");

    // A watch that ran and was then removed by the user is remembered as
    // not wanted: nothing is fetched for it, it is not listed, and the Selu
    // does not come up with the address again.
    let removed = call(&app, false, WATCH_REMOVE, json!({ "id": id })).await;
    assert_eq!(removed["removed"], true);
    assert!(listed(&app, &id).await.is_none());
    assert_eq!(source_rows(&app).await, 1);
    let before = site.requests().await.len();
    tick(&app).await;
    assert_eq!(
        watch::poll_due(&app.state, Utc::now() + Duration::days(2))
            .await
            .unwrap(),
        0
    );
    assert_eq!(site.requests().await.len(), before);
    let again = call(&app, true, WATCH_ADD, json!({ "url": site.url("/a") })).await;
    assert_eq!(again["declined"]["id"], id.as_str());
    assert!(listed(&app, &id).await.is_none());

    // Taking away what is already gone changes nothing.
    let twice = call(&app, false, WATCH_REMOVE, json!({ "id": id })).await;
    assert_ne!(twice["removed"], true);

    // The user asking for the address in a chat still starts it.
    let asked = call(&app, false, WATCH_ADD, json!({ "url": site.url("/a") })).await;
    assert_eq!(asked["watching"]["id"], id.as_str());
    assert_eq!(asked["watching"]["state"], "watched");
    assert_eq!(source_rows(&app).await, 1);
}
