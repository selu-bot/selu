use super::*;
use crate::devices::registry::tests as fixtures;
use crate::providers::contract::tests::contacts_descriptor;
use crate::providers::contract::{Origin, validate};
use crate::providers::ingest::{ingest_context, tests::seeded_source};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::Row;

fn compiled(descriptor: &Value) -> CompiledFeed {
    validate(Origin::Device, descriptor)
        .declaration
        .unwrap()
        .context[0]
        .compile()
        .unwrap()
}

fn observed() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 14, 8, 0, 0).unwrap()
}

fn batch<'a>(items: &'a [Value], removed: &'a [String], full: bool) -> ContextBatch<'a> {
    ContextBatch {
        items,
        removed_ids: removed,
        full,
        window: None,
        device_id: None,
        observed_at: observed(),
        tz: chrono_tz::UTC,
    }
}

async fn take(
    db: &SqlitePool,
    source: &Source,
    items: &[Value],
    removed: &[&str],
    full: bool,
) -> IngestReport {
    let removed: Vec<String> = removed.iter().map(|id| id.to_string()).collect();
    ingest_context(
        db,
        source,
        &compiled(&contacts_descriptor()),
        &batch(items, &removed, full),
    )
    .await
    .unwrap()
}

/// `(name, nickname, relation, birthday, importance, source)` of everyone.
async fn everyone(
    db: &SqlitePool,
) -> Vec<(
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    String,
)> {
    sqlx::query_as(
        "SELECT name, nickname, relation, birthday, importance, source FROM people ORDER BY name",
    )
    .fetch_all(db)
    .await
    .unwrap()
}

async fn signal_kinds(db: &SqlitePool) -> Vec<(String, String, Option<String>)> {
    sqlx::query_as("SELECT kind, title, hint_importance FROM signals ORDER BY kind, title")
        .fetch_all(db)
        .await
        .unwrap()
}

fn anna() -> Value {
    json!({ "id": "c1", "name": "Anna Weber", "nickname": "Anni",
            "relations": [ { "label": "sister", "name": "Maria Weber" } ],
            "birthday": "03-14", "dates": [ { "label": "anniversary", "date": "06-02" } ], "hash": "h1" })
}

fn ben() -> Value {
    json!({ "id": "c2", "name": "Ben Okafor", "birthday": "1990-11-30", "hash": "h2" })
}

#[test]
fn yearly_dates_read_both_forms_and_come_round_every_year() {
    let no_year = YearlyDate::parse("03-14").unwrap();
    assert_eq!((no_year.year, no_year.month, no_year.day), (None, 3, 14));
    assert_eq!(YearlyDate::parse("--03-14").unwrap(), no_year);
    let with_year = YearlyDate::parse("1990-03-14").unwrap();
    assert_eq!(with_year.year, Some(1990));
    assert_eq!(with_year.as_text(), "1990-03-14");
    assert_eq!(no_year.as_text(), "03-14");
    assert_eq!(
        YearlyDate::parse("1990-03-14T00:00:00Z").unwrap(),
        with_year
    );
    // The year address books use for "no year".
    assert_eq!(YearlyDate::parse("1604-03-14").unwrap(), no_year);
    for bad in ["", "14.03.", "13-40", "02-30", "2023-02-29", "March"] {
        assert!(YearlyDate::parse(bad).is_none(), "{bad}");
    }

    let day = |year, month, day| NaiveDate::from_ymd_opt(year, month, day).unwrap();
    assert_eq!(
        no_year.next_occurrence(day(2027, 3, 11)),
        Some(day(2027, 3, 14))
    );
    assert_eq!(
        no_year.next_occurrence(day(2027, 3, 14)),
        Some(day(2027, 3, 14))
    );
    assert_eq!(
        no_year.next_occurrence(day(2027, 3, 15)),
        Some(day(2028, 3, 14))
    );
    assert_eq!(with_year.turns(day(2027, 3, 14)), Some(37));
    assert_eq!(no_year.turns(day(2027, 3, 14)), None);

    // 29 February: the 28th in a year without one, the 29th in a leap year.
    let leap = YearlyDate::parse("02-29").unwrap();
    assert_eq!(
        leap.next_occurrence(day(2027, 2, 1)),
        Some(day(2027, 2, 28))
    );
    assert_eq!(
        leap.next_occurrence(day(2028, 2, 1)),
        Some(day(2028, 2, 29))
    );
    assert_eq!(
        leap.next_occurrence(day(2027, 3, 1)),
        Some(day(2028, 2, 29))
    );
    let leap_born = YearlyDate::parse("1996-02-29").unwrap();
    assert_eq!(leap_born.turns(day(2027, 2, 28)), Some(31));
}

#[test]
fn identifiers_are_read_in_both_shapes_and_normalised() {
    let typed = identifiers_of(&json!({ "identifiers": [
        { "type": "email", "value": " Anna.Weber@Example.TEST " },
        { "type": "phone", "value": "+49 (170) 123-45 67" },
        { "type": "Phone", "value": "0170 1234567" },
        { "type": "email", "value": "anna.weber@example.test" },
        { "type": "handle", "value": "@anni" },
        { "type": "phone", "value": "none" },
        { "value": "no-type@example.test" },
        42
    ] }));
    let pairs: Vec<(&str, &str)> = typed
        .iter()
        .map(|identifier| (identifier.kind.as_str(), identifier.value.as_str()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("email", "anna.weber@example.test"),
            ("phone", "+491701234567"),
            ("phone", "01701234567"),
            ("handle", "@anni"),
            ("email", "no-type@example.test"),
        ]
    );
    let plain = identifiers_of(&json!({ "identifiers": ["Anna@Example.test", "+49 170 1234567"] }));
    assert_eq!(plain[0].kind, "email");
    assert_eq!(plain[0].value, "anna@example.test");
    assert_eq!(plain[1].kind, "phone");
    assert_eq!(plain[1].value, "+491701234567");
    assert!(identifiers_of(&json!({})).is_empty());
}

#[tokio::test]
async fn the_first_fill_is_silent_and_later_changes_are_told_once() {
    let db = fixtures::test_db().await;
    let source = seeded_source(&db, &contacts_descriptor()).await;

    // The whole address book arrives: people, no context items, no signals.
    let first = take(
        &db,
        &source,
        &[anna(), ben(), json!({ "nickname": "no id" })],
        &[],
        true,
    )
    .await;
    assert_eq!(
        (first.added, first.changed, first.removed, first.skipped),
        (2, 0, 0, 1)
    );
    assert!(first.signal_ids.is_empty());
    assert!(signal_kinds(&db).await.is_empty());
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM context_items")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(stored, 0);
    assert_eq!(
        everyone(&db).await,
        vec![
            (
                "Anna Weber".into(),
                Some("Anni".into()),
                None,
                Some("03-14".into()),
                1,
                "device:contacts".into()
            ),
            (
                "Ben Okafor".into(),
                None,
                None,
                Some("1990-11-30".into()),
                1,
                "device:contacts".into()
            ),
        ]
    );
    let details: String =
        sqlx::query_scalar("SELECT details_json FROM people WHERE name = 'Anna Weber'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&details).unwrap(),
        json!({ "relations": [ { "label": "sister", "name": "Maria Weber" } ],
                "dates": [ { "label": "anniversary", "date": "06-02" } ] })
    );

    // The same upload again: nothing changes, nothing is said.
    let again = take(&db, &source, &[anna(), ben()], &[], true).await;
    assert_eq!((again.added, again.changed, again.unchanged), (0, 0, 2));

    // Later: someone new, and a nickname changes. Both are told, as low.
    let mut renamed = anna();
    renamed["nickname"] = json!("Annie");
    let carla = json!({ "id": "c3", "name": "Carla Diaz" });
    let delta = take(&db, &source, &[renamed.clone(), carla], &[], false).await;
    assert_eq!((delta.added, delta.changed), (1, 1));
    assert_eq!(
        signal_kinds(&db).await,
        vec![
            (
                "person.added".into(),
                "Carla Diaz".into(),
                Some("low".into())
            ),
            (
                "person.changed".into(),
                "Anna Weber".into(),
                Some("low".into())
            ),
        ]
    );
    let payload: String =
        sqlx::query_scalar("SELECT payload_json FROM signals WHERE kind = 'person.changed'")
            .fetch_one(&db)
            .await
            .unwrap();
    let payload: Value = serde_json::from_str(&payload).unwrap();
    assert_eq!(payload["concept"], "person");
    assert_eq!(payload["item"]["nickname"], "Annie");
    assert!(payload["person_id"].is_string());

    // Named as deleted: the link and the person this provider brought go.
    let deleted = take(&db, &source, &[], &["c2", "never-seen"], false).await;
    assert_eq!(deleted.removed, 1);
    // A complete batch without Carla: she is gone as well. Nothing is announced.
    let full = take(&db, &source, &[renamed], &[], true).await;
    assert_eq!(full.removed, 1);
    let names: Vec<String> = everyone(&db)
        .await
        .into_iter()
        .map(|person| person.0)
        .collect();
    assert_eq!(names, vec!["Anna Weber"]);
    let links: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people_links")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(links, 1);
    assert_eq!(signal_kinds(&db).await.len(), 2);
}

#[tokio::test]
async fn someone_already_known_by_name_is_joined_and_what_the_user_said_survives() {
    let db = fixtures::test_db().await;
    let source = seeded_source(&db, &contacts_descriptor()).await;
    let user = &source.user_id;
    // The user told their Selu about Anna before any address book arrived.
    sqlx::query(
        "INSERT INTO people (id, user_id, name, relation, importance, notes, source)
         VALUES ('p-anna', ?, 'anna  weber', 'sister', 3, 'likes tulips', 'user')",
    )
    .bind(user)
    .execute(&db)
    .await
    .unwrap();
    // Two people share a name: neither can be told apart, so a third is made.
    for id in ["p-ben-1", "p-ben-2"] {
        sqlx::query(
            "INSERT INTO people (id, user_id, name, source) VALUES (?, ?, 'Ben Okafor', 'user')",
        )
        .bind(id)
        .bind(user)
        .execute(&db)
        .await
        .unwrap();
    }

    let report = take(&db, &source, &[anna(), ben()], &[], true).await;
    assert_eq!((report.added, report.changed), (1, 1));
    let row = sqlx::query(
        "SELECT name, nickname, relation, birthday, importance, notes, source FROM people WHERE id = 'p-anna'",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    // Joined, filled in — and still the user's: name, relation, importance, notes.
    assert_eq!(row.get::<String, _>("name"), "anna  weber");
    assert_eq!(row.get::<String, _>("nickname"), "Anni");
    assert_eq!(row.get::<String, _>("birthday"), "03-14");
    assert_eq!(row.get::<String, _>("relation"), "sister");
    assert_eq!(row.get::<i64, _>("importance"), 3);
    assert_eq!(row.get::<String, _>("notes"), "likes tulips");
    assert_eq!(row.get::<String, _>("source"), "user");
    let linked: String =
        sqlx::query_scalar("SELECT person_id FROM people_links WHERE external_id = 'c1'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(linked, "p-anna");
    let bens: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE name = 'Ben Okafor'")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(bens, 3);

    // A provider that states a relation fills it only while there is none.
    let with_relation = {
        let mut descriptor = contacts_descriptor();
        descriptor["context"][0]["map"]["relation"] = json!("$.relation");
        compiled(&descriptor)
    };
    let mut anna_again = anna();
    anna_again["relation"] = json!("colleague");
    let mut ben_again = ben();
    ben_again["relation"] = json!("neighbour");
    ingest_context(
        &db,
        &source,
        &with_relation,
        &batch(&[anna_again, ben_again.clone()], &[], false),
    )
    .await
    .unwrap();
    let relation = |id: &str| {
        let db = db.clone();
        let id = id.to_string();
        async move {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT p.relation FROM people p JOIN people_links l ON l.person_id = p.id WHERE l.external_id = ?",
            )
            .bind(id)
            .fetch_one(&db)
            .await
            .unwrap()
        }
    };
    assert_eq!(relation("c1").await.as_deref(), Some("sister"));
    assert_eq!(relation("c2").await.as_deref(), Some("neighbour"));
    // The user corrects it; the provider's next word does not undo that.
    sqlx::query("UPDATE people SET relation = 'friend', importance = 2 WHERE id = (SELECT person_id FROM people_links WHERE external_id = 'c2')")
        .execute(&db)
        .await
        .unwrap();
    ben_again["relation"] = json!("tenant");
    ben_again["nickname"] = json!("Benny");
    ingest_context(
        &db,
        &source,
        &with_relation,
        &batch(&[ben_again], &[], false),
    )
    .await
    .unwrap();
    assert_eq!(relation("c2").await.as_deref(), Some("friend"));
    let importance: i64 = sqlx::query_scalar(
        "SELECT importance FROM people WHERE id = (SELECT person_id FROM people_links WHERE external_id = 'c2')",
    )
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(importance, 2);

    // The address book drops both: Anna was there before and stays; the Ben
    // it brought goes, the two the user made stay.
    let gone = take(&db, &source, &[], &["c1", "c2"], false).await;
    assert_eq!(gone.removed, 2);
    let left: Vec<String> = sqlx::query_scalar("SELECT id FROM people ORDER BY id")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(left, vec!["p-anna", "p-ben-1", "p-ben-2"]);
}

#[tokio::test]
async fn identifiers_are_merged_as_confirmed_and_are_no_change_to_the_person() {
    let db = fixtures::test_db().await;
    let source = seeded_source(&db, &contacts_descriptor()).await;
    let user = &source.user_id;
    // Anna is known, with an address a mail once carried next to her name.
    sqlx::query(
        r#"INSERT INTO people (id, user_id, name, identifiers_json, source)
           VALUES ('p-anna', ?, 'Anna Weber', '[{"type":"email","value":"anna@example.test","confirmed":false}]', 'user')"#,
    )
    .bind(user)
    .execute(&db)
    .await
    .unwrap();
    take(&db, &source, &[anna()], &[], true).await;

    // The server asked about her: the next block carries her identifiers.
    let mut asked = anna();
    asked["identifiers"] = json!([
        { "type": "email", "value": "Anna@Example.test" },
        { "type": "phone", "value": "+49 170 1234567" }
    ]);
    let report = take(&db, &source, &[asked.clone()], &[], false).await;
    assert_eq!((report.changed, report.unchanged), (0, 1));
    assert!(report.signal_ids.is_empty());
    let stored = || async {
        let raw: String =
            sqlx::query_scalar("SELECT identifiers_json FROM people WHERE id = 'p-anna'")
                .fetch_one(&db)
                .await
                .unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()
    };
    let expected = json!([
        { "type": "email", "value": "anna@example.test", "provider_id": "device:contacts", "confirmed": true },
        { "type": "phone", "value": "+491701234567", "provider_id": "device:contacts", "confirmed": true }
    ]);
    assert_eq!(stored().await, expected);
    // Sent again, in the other shape: still one entry each.
    asked["identifiers"] = json!(["anna@example.test", "+49 170 1234567"]);
    take(&db, &source, &[asked], &[], false).await;
    assert_eq!(stored().await, expected);
    // No signal ever carries them.
    let leaked: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM signals WHERE payload_json LIKE '%example.test%'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(leaked, 0);

    // The address book lets go of her: she stays (the user knew her), the
    // identifiers it gave do not.
    take(&db, &source, &[], &["c1"], false).await;
    assert_eq!(stored().await, json!([]));
}

#[tokio::test]
async fn people_are_found_by_name_nickname_or_relation_whatever_the_spelling() {
    let db = fixtures::test_db().await;
    let source = seeded_source(&db, &contacts_descriptor()).await;
    let user = &source.user_id;
    take(
        &db,
        &source,
        &[
            anna(),
            ben(),
            json!({ "id": "c3", "name": "José Müller", "identifiers": ["jose@example.test"] }),
        ],
        &[],
        true,
    )
    .await;
    sqlx::query(
        "UPDATE people SET relation = 'Zahnärztin', importance = 2 WHERE name = 'Ben Okafor'",
    )
    .execute(&db)
    .await
    .unwrap();

    let names = |found: &[Value]| -> Vec<String> {
        found
            .iter()
            .map(|person| person["name"].as_str().unwrap().to_string())
            .collect()
    };
    let (found, more) = search(&db, user, "jose mull", 10).await.unwrap();
    assert_eq!(names(&found), vec!["José Müller"]);
    assert!(!more);
    assert_eq!(
        found[0]["identifiers"],
        json!([ { "type": "email", "value": "jose@example.test" } ])
    );
    let (found, _) = search(&db, user, "ANNI", 10).await.unwrap();
    assert_eq!(
        found,
        vec![json!({
            "name": "Anna Weber", "importance": 1, "nickname": "Anni", "birthday": "03-14",
            "dates": [ { "label": "anniversary", "date": "06-02" } ],
            "relations": [ { "label": "sister", "name": "Maria Weber" } ]
        })]
    );
    let (found, _) = search(&db, user, "zahnarzt", 10).await.unwrap();
    assert_eq!(names(&found), vec!["Ben Okafor"]);
    // The most important first; more than fit are announced.
    let (found, more) = search(&db, user, "e", 2).await.unwrap();
    assert_eq!(names(&found), vec!["Ben Okafor", "Anna Weber"]);
    assert!(more);
    let (found, _) = search(&db, user, "nobody", 10).await.unwrap();
    assert!(found.is_empty());
    // Another user's people are never found.
    let stranger = fixtures::seed_user(&db).await;
    assert!(
        search(&db, &stranger, "anna", 10)
            .await
            .unwrap()
            .0
            .is_empty()
    );
}

#[tokio::test]
async fn only_people_who_matter_and_have_a_date_are_planned_for() {
    let db = fixtures::test_db().await;
    let source = seeded_source(&db, &contacts_descriptor()).await;
    take(
        &db,
        &source,
        &[anna(), ben(), json!({ "id": "c3", "name": "Carla Diaz" })],
        &[],
        true,
    )
    .await;
    sqlx::query("UPDATE people SET importance = 0 WHERE name = 'Ben Okafor'")
        .execute(&db)
        .await
        .unwrap();
    let dated = with_yearly_dates(&db, &source.user_id).await.unwrap();
    assert_eq!(dated.len(), 1);
    assert_eq!(dated[0].name, "Anna Weber");
    let labels: Vec<&str> = dated[0]
        .dates
        .iter()
        .map(|(label, _)| label.as_str())
        .collect();
    assert_eq!(labels, vec!["birthday", "anniversary"]);
}
