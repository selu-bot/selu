//! Two skills whose packages call their capability by the same name and
//! give their tools the same names: a made-up pair, `north` and `south`,
//! that both keep letters.

use std::path::{Path, PathBuf};

use serde_json::json;
use sqlx::SqlitePool;

use super::*;
use crate::llm::provider::LlmResponse;
use crate::permissions::CredentialStore;
use crate::permissions::tool_policy::{self, ToolPolicy};
use crate::proactive::test_support::{TestApp, chat, install_skill, test_app};

const NORTH: &str = "twin-north";
const SOUTH: &str = "twin-south";
/// The name both packages give their capability.
const NAME: &str = "letters";

/// What one twin's package says.
struct Twin {
    id: &'static str,
    display: &'static str,
    capability: &'static str,
    formerly: &'static [&'static str],
    /// Fields each person fills in; the first two are required.
    user_fields: &'static [&'static str],
    system_fields: &'static [&'static str],
    tools: &'static [&'static str],
}

const NORTH_TWIN: Twin = Twin {
    id: NORTH,
    display: "North Letters",
    capability: NAME,
    formerly: &[],
    user_fields: &["ADDRESS", "APP_KEY"],
    system_fields: &["SERVER"],
    tools: &["read", "send"],
};

const SOUTH_TWIN: Twin = Twin {
    id: SOUTH,
    display: "South Letters",
    capability: NAME,
    formerly: &[],
    user_fields: &["ADDRESS", "SECRET", "HOST"],
    system_fields: &[],
    tools: &["read", "send", "probe"],
};

/// The south twin after its package gave its capability a name of its own.
const SOUTH_RENAMED: Twin = Twin {
    capability: "south-letters",
    formerly: &[NAME],
    ..SOUTH_TWIN
};

async fn write_package(root: &Path, twin: &Twin) -> PathBuf {
    let dir = root.join(twin.id);
    let capability_dir = dir.join("capabilities").join("main");
    let _ = tokio::fs::remove_dir_all(&dir).await;
    tokio::fs::create_dir_all(&capability_dir).await.unwrap();
    tokio::fs::write(
        dir.join("agent.yaml"),
        format!("id: {}\nname: {}\n", twin.id, twin.display),
    )
    .await
    .unwrap();
    tokio::fs::write(
        dir.join("agent.md"),
        format!(
            "You keep the letters of {}. Look with {}__read first.",
            twin.display, twin.capability
        ),
    )
    .await
    .unwrap();

    let mut manifest = format!(
        "id: {}\nclass: tool\nimage: fixture/{}:1\n",
        twin.capability, twin.id
    );
    if !twin.formerly.is_empty() {
        manifest.push_str(&format!("formerly: [{}]\n", twin.formerly.join(", ")));
    }
    manifest.push_str("credentials:\n");
    for (index, field) in twin.user_fields.iter().enumerate() {
        manifest.push_str(&format!(
            "  - name: {field}\n    scope: user\n    required: {}\n",
            index < 2
        ));
    }
    for field in twin.system_fields {
        manifest.push_str(&format!(
            "  - name: {field}\n    scope: system\n    required: false\n"
        ));
    }
    manifest.push_str("tools:\n");
    for tool in twin.tools {
        manifest.push_str(&format!(
            "  - name: {tool}\n    description: \"{tool} of {}\"\n    recommended_policy: allow\n    input_schema:\n      type: object\n      properties: {{}}\n",
            twin.display
        ));
        if *tool == "read" {
            manifest.push_str("    risk: read\n");
        }
    }
    // Both let the Selu watch for new letters, and call that the same.
    manifest.push_str(&format!(
        r#"proactivity:
  contract: 1
  label: {{ en: "{display}", de: "{display}" }}
  signals:
    - kind: letter
      label: {{ en: Letter, de: Brief }}
      seen_in: {{ en: a letter, de: einem Brief }}
      description: A letter somebody wrote to the user.
      importance: normal
      urgency: today
      sensitivity: normal
      item:
        id: $.id
        title: "{{{{subject}}}}"
        occurred_at: $.at
  watchers:
    - id: inbox
      label: {{ en: "New letters of {display}", de: "Neue Briefe von {display}" }}
      tool: read
      args: {{}}
      items: $.letters
      emits: letter
      min_interval_s: 120
      max_interval_s: 3600
"#,
        display = twin.display
    ));
    tokio::fs::write(capability_dir.join("manifest.yaml"), manifest)
        .await
        .unwrap();
    tokio::fs::write(
        capability_dir.join("prompt.md"),
        format!(
            "Notes of {}: {}__send hands a letter over.",
            twin.display, twin.capability
        ),
    )
    .await
    .unwrap();
    dir
}

/// A database as an installation has it, with two people, and where its
/// skill packages are.
async fn database() -> (
    SqlitePool,
    CredentialStore,
    PathBuf,
    crate::test_scratch::Scratch,
) {
    let scratch = crate::test_scratch::Scratch::new("selu-twin-test");
    let root = scratch.path().to_path_buf();
    let url = format!("sqlite://{}?mode=rwc", root.join("selu.db").display());
    let db = crate::persistence::db::connect(&url).await.unwrap();
    for person in ["jan", "colleague", "both"] {
        sqlx::query(
            "INSERT INTO users (id, username, display_name, password_hash, language, timezone)
             VALUES (?, ?, ?, 'x', 'en', 'UTC')",
        )
        .bind(person)
        .bind(person)
        .bind(person)
        .execute(&db)
        .await
        .unwrap();
    }
    let store = CredentialStore::new(db.clone(), [7u8; 32]);
    (db, store, root, scratch)
}

/// A skill's row, as an installation that finished some days ago left it.
async fn installed(db: &SqlitePool, twin: &Twin, days_ago: i64) {
    sqlx::query(
        "INSERT INTO skills (id, display_name, version, is_bundled, setup_complete, installed_at)
         VALUES (?, ?, '1.0.0', 0, 1, datetime('now', ?))",
    )
    .bind(twin.id)
    .bind(twin.display)
    .bind(format!("-{days_ago} days"))
    .execute(db)
    .await
    .unwrap();
}

/// The names of what one person has stored under a key, in order.
async fn fields(db: &SqlitePool, user_id: &str, key: &str) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT credential_name FROM user_credentials
         WHERE user_id = ? AND capability_id = ? ORDER BY credential_name",
    )
    .bind(user_id)
    .bind(key)
    .fetch_all(db)
    .await
    .unwrap()
}

/// The tools that have a setting for everyone under a key, with it.
async fn settings(db: &SqlitePool, key: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT tool_name, policy FROM global_tool_policies
         WHERE capability_id = ? ORDER BY tool_name",
    )
    .bind(key)
    .fetch_all(db)
    .await
    .unwrap()
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

/// Everything both twins stored under the one name, as a Selu from before
/// there were keys has it:
///
/// * `jan` connected the north twin only,
/// * `colleague` connected the south twin only,
/// * `both` connected both (the address is whichever was saved last),
/// * the tools were allowed for both at once, `jan` blocked sending for
///   himself, and the south twin has a tool of its own,
/// * an administrator entered a server for the north twin and let the
///   south twin reach one more address for `colleague`.
async fn store_under_one_name(db: &SqlitePool, store: &CredentialStore) {
    for (person, field, value) in [
        ("jan", "ADDRESS", "jan@north.example"),
        ("jan", "APP_KEY", "north-key-of-jan"),
        ("colleague", "ADDRESS", "colleague@south.example"),
        ("colleague", "SECRET", "south-secret-of-colleague"),
        ("colleague", "HOST", "south.example"),
        ("both", "ADDRESS", "both@south.example"),
        ("both", "APP_KEY", "north-key-of-both"),
        ("both", "SECRET", "south-secret-of-both"),
    ] {
        store.set_user(person, NAME, field, value).await.unwrap();
    }
    store
        .set_system(NAME, "SERVER", "north.example")
        .await
        .unwrap();
    tool_policy::set_global_policies(
        db,
        &[
            (NAME.to_string(), "read".to_string(), ToolPolicy::Allow),
            (NAME.to_string(), "send".to_string(), ToolPolicy::Ask),
            (NAME.to_string(), "probe".to_string(), ToolPolicy::Allow),
        ],
    )
    .await
    .unwrap();
    tool_policy::set_policies(
        db,
        "jan",
        &[(NAME.to_string(), "send".to_string(), ToolPolicy::Block)],
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO user_network_host_policies (id, user_id, agent_id, capability_id, host, policy)
         VALUES ('h1', 'colleague', ?, ?, 'own.example:993', 'allow')",
    )
    .bind(SOUTH)
    .bind(NAME)
    .execute(db)
    .await
    .unwrap();
}

/// What a Selu from before there were keys kept once per person under the
/// one name: the link to their account, what it watches for them and how
/// far it has read, whom they let it write to, and a question that waits.
async fn kept_per_person_under_one_name(db: &SqlitePool) {
    sqlx::query(
        "INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash)
         VALUES ('skill:letters', 'skill', 1, '{}', 'as-it-was')",
    )
    .execute(db)
    .await
    .unwrap();
    for person in ["jan", "colleague", "both"] {
        sqlx::query(
            "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name, cursor_json)
             VALUES (?, ?, 'skill:letters', 'inbox', 'watch', 'New letters', ?)",
        )
        .bind(format!("watch-of-{person}"))
        .bind(person)
        .bind(format!(r#"{{"after":"read-by-{person}"}}"#))
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO skill_connections (user_id, capability_id, account) VALUES (?, ?, ?)",
        )
        .bind(person)
        .bind(NAME)
        .bind(format!("account of {person}"))
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO recipient_trust (id, user_id, capability_id, tool_name, recipient_key, answer)
             VALUES (?, ?, ?, 'send', 'anna@example.org', 'yes')",
        )
        .bind(format!("trust-of-{person}"))
        .bind(person)
        .bind(NAME)
        .execute(db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO approvals
                (id, user_id, capability_id, tool_name, call_name, args_json, summary, risk,
                 expires_at)
             VALUES (?, ?, ?, 'send', 'letters__send', '{}', 'Send a letter', 'external',
                     datetime('now', '+1 day'))",
        )
        .bind(format!("question-for-{person}"))
        .bind(person)
        .bind(NAME)
        .execute(db)
        .await
        .unwrap();
    }
}

/// Under which key something that is kept once per person is, by its table.
async fn kept_under(db: &SqlitePool, table: &str, column: &str, person: &str) -> Vec<String> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT {column} FROM {table} WHERE user_id = ? ORDER BY {column}"
    )))
    .bind(person)
    .fetch_all(db)
    .await
    .unwrap()
}

#[tokio::test]
async fn what_is_kept_once_per_person_goes_with_the_skill_they_use() {
    let (db, store, root, _scratch) = database().await;
    write_package(&root, &NORTH_TWIN).await;
    write_package(&root, &SOUTH_TWIN).await;
    installed(&db, &NORTH_TWIN, 30).await;
    installed(&db, &SOUTH_TWIN, 0).await;
    store_under_one_name(&db, &store).await;
    kept_per_person_under_one_name(&db).await;

    let splits = settle(&db, &root.display().to_string()).await.unwrap();
    assert_eq!(splits.len(), 1);
    // The colleague's link and the colleague's watch.
    assert_eq!(splits[0].people_moved, 2);

    // Jan uses the north twin: nothing of his moved.
    // The colleague uses the south twin: all of it is the south twin's, and
    // the watch is the same one, with how far it had read.
    // Someone who uses both keeps it with the twin that keeps the name, and
    // is linked with the other one as well.
    for (table, column, jan, colleague, both) in [
        (
            "skill_connections",
            "capability_id",
            vec!["letters"],
            vec!["letters-2"],
            vec!["letters", "letters-2"],
        ),
        (
            "sources",
            "provider_id",
            vec!["skill:letters"],
            vec!["skill:letters-2"],
            vec!["skill:letters"],
        ),
        (
            "recipient_trust",
            "capability_id",
            vec!["letters"],
            vec!["letters-2"],
            vec!["letters"],
        ),
        (
            "approvals",
            "call_name",
            vec!["letters__send"],
            vec!["letters-2__send"],
            vec!["letters__send"],
        ),
        (
            "approvals",
            "capability_id",
            vec!["letters"],
            vec!["letters-2"],
            vec!["letters"],
        ),
    ] {
        assert_eq!(kept_under(&db, table, column, "jan").await, jan, "{table}");
        assert_eq!(
            kept_under(&db, table, column, "colleague").await,
            colleague,
            "{table}"
        );
        assert_eq!(
            kept_under(&db, table, column, "both").await,
            both,
            "{table}"
        );
    }
    let (id, cursor): (String, String) =
        sqlx::query_as("SELECT id, cursor_json FROM sources WHERE user_id = 'colleague'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(id, "watch-of-colleague");
    assert_eq!(cursor, r#"{"after":"read-by-colleague"}"#);

    // What the south twin declared is read from its package when the skills
    // are loaded: what holds the place until then is marked as never read.
    let hash: String =
        sqlx::query_scalar("SELECT declaration_hash FROM providers WHERE id = 'skill:letters-2'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(hash, "");

    // The next start moves nothing more.
    assert!(
        settle(&db, &root.display().to_string())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        kept_under(&db, "sources", "provider_id", "jan").await,
        ["skill:letters"]
    );
}

#[tokio::test]
async fn a_selu_where_two_skills_shared_a_name_comes_out_right_without_anyone_setting_up_again() {
    let (db, store, root, _scratch) = database().await;
    write_package(&root, &NORTH_TWIN).await;
    write_package(&root, &SOUTH_TWIN).await;
    installed(&db, &NORTH_TWIN, 30).await;
    installed(&db, &SOUTH_TWIN, 0).await;
    store_under_one_name(&db, &store).await;

    let splits = settle(&db, &root.display().to_string()).await.unwrap();

    // The skill that was there first keeps the name; the other has its own.
    assert_eq!(of_skill(&db, NORTH).await.unwrap()[NAME], NAME);
    let south = of_skill(&db, SOUTH).await.unwrap()[NAME].clone();
    assert_eq!(south, "letters-2");
    assert_eq!(splits.len(), 1);
    assert_eq!(splits[0].keeps.as_deref(), Some(NORTH));

    // Jan connected the north twin only: all of it is where it was, and
    // nothing of his is the south twin's.
    assert_eq!(fields(&db, "jan", NAME).await, ["ADDRESS", "APP_KEY"]);
    assert!(fields(&db, "jan", &south).await.is_empty());
    assert_eq!(
        store
            .get_user("jan", NAME, "APP_KEY")
            .await
            .unwrap()
            .as_deref(),
        Some("north-key-of-jan")
    );

    // The colleague connected the south twin only: all of it is the south
    // twin's now, readable as before, and the north twin has nothing of it.
    assert_eq!(
        fields(&db, "colleague", &south).await,
        ["ADDRESS", "HOST", "SECRET"]
    );
    assert!(fields(&db, "colleague", NAME).await.is_empty());
    assert_eq!(
        store
            .get_user("colleague", &south, "SECRET")
            .await
            .unwrap()
            .as_deref(),
        Some("south-secret-of-colleague")
    );
    assert_eq!(
        store
            .get_user("colleague", &south, "ADDRESS")
            .await
            .unwrap()
            .as_deref(),
        Some("colleague@south.example")
    );

    // Someone who connected both keeps both: what only one of them asks for
    // is that one's, and the field both ask for is with each.
    assert_eq!(fields(&db, "both", NAME).await, ["ADDRESS", "APP_KEY"]);
    assert_eq!(fields(&db, "both", &south).await, ["ADDRESS", "SECRET"]);

    // What the administrator entered for the north twin stays its own.
    assert_eq!(
        store.get_system(NAME, "SERVER").await.unwrap().as_deref(),
        Some("north.example")
    );
    assert!(store.list_system(&south).await.unwrap().is_empty());

    // Every tool is allowed as it was, for each of them; the tool only the
    // south twin has is only the south twin's.
    assert_eq!(
        settings(&db, NAME).await,
        pairs(&[("read", "allow"), ("send", "ask")])
    );
    assert_eq!(
        settings(&db, &south).await,
        pairs(&[("probe", "allow"), ("read", "allow"), ("send", "ask")])
    );
    let blocked: Vec<String> = sqlx::query_scalar(
        "SELECT capability_id FROM tool_policies
         WHERE user_id = 'jan' AND tool_name = 'send' AND policy = 'block' ORDER BY capability_id",
    )
    .fetch_all(&db)
    .await
    .unwrap();
    assert_eq!(
        blocked,
        [NAME, south.as_str()],
        "what Jan blocked stays blocked"
    );

    // What was stored per skill follows the skill.
    let host: String = sqlx::query_scalar(
        "SELECT capability_id FROM user_network_host_policies WHERE agent_id = ?",
    )
    .bind(SOUTH)
    .fetch_one(&db)
    .await
    .unwrap();
    assert_eq!(host, south);

    // The next start finds nothing left to do and changes nothing.
    let before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_credentials")
        .fetch_one(&db)
        .await
        .unwrap();
    assert!(
        settle(&db, &root.display().to_string())
            .await
            .unwrap()
            .is_empty()
    );
    let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_credentials")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(before, after);
    assert_eq!(of_skill(&db, SOUTH).await.unwrap()[NAME], south);
}

#[tokio::test]
async fn keys_that_were_given_while_the_skills_were_loaded_are_still_told_apart_on_the_next_start()
{
    // A start on which the skills could not be given their keys in one go
    // (the step failed and changed nothing) loads them one by one, and each
    // gets its key then. Nothing stored has been told apart yet.
    let (db, store, root, _scratch) = database().await;
    let north_dir = write_package(&root, &NORTH_TWIN).await;
    let south_dir = write_package(&root, &SOUTH_TWIN).await;
    installed(&db, &NORTH_TWIN, 30).await;
    installed(&db, &SOUTH_TWIN, 0).await;
    store_under_one_name(&db, &store).await;
    let loaded = loader::load_installed(&db, &root.display().to_string())
        .await
        .unwrap();
    assert_eq!(loaded.len(), 2);
    assert!(north_dir.exists() && south_dir.exists());
    assert_eq!(of_skill(&db, NORTH).await.unwrap()[NAME], NAME);
    let south = of_skill(&db, SOUTH).await.unwrap()[NAME].clone();
    assert_eq!(
        south, "letters-2",
        "the skill that was installed first has the name, also when they are loaded one by one"
    );
    assert_eq!(
        fields(&db, "colleague", NAME).await,
        ["ADDRESS", "HOST", "SECRET"]
    );
    assert!(fields(&db, "colleague", &south).await.is_empty());

    // The next start still knows that it has not looked, and does.
    let splits = settle(&db, &root.display().to_string()).await.unwrap();
    assert_eq!(splits.len(), 1);
    assert_eq!(splits[0].skill_id, SOUTH);
    assert_eq!(
        fields(&db, "colleague", &south).await,
        ["ADDRESS", "HOST", "SECRET"]
    );
    assert!(fields(&db, "colleague", NAME).await.is_empty());
    assert_eq!(fields(&db, "jan", NAME).await, ["ADDRESS", "APP_KEY"]);
    assert_eq!(
        settings(&db, &south).await,
        pairs(&[("probe", "allow"), ("read", "allow"), ("send", "ask")])
    );

    // And only once.
    assert!(
        settle(&db, &root.display().to_string())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_notes_of_one_capability_name_the_tools_of_another_as_the_model_sees_them() {
    // The south twin has a second capability whose notes send the model to a
    // tool of the first, whose name is taken by the north twin.
    let (db, _store, root, _scratch) = database().await;
    write_package(&root, &NORTH_TWIN).await;
    let dir = write_package(&root, &SOUTH_TWIN).await;
    let more = dir.join("capabilities").join("more");
    tokio::fs::create_dir_all(&more).await.unwrap();
    tokio::fs::write(
        more.join("manifest.yaml"),
        "id: ledgers\nclass: tool\nimage: fixture/ledgers:1\ntools:\n  - name: sum\n    description: \"Adds up what letters__read found\"\n    recommended_policy: allow\n    input_schema:\n      type: object\n      properties: {}\n",
    )
    .await
    .unwrap();
    tokio::fs::write(
        more.join("prompt.md"),
        "Read with letters__read, then add up with ledgers__sum.",
    )
    .await
    .unwrap();
    installed(&db, &NORTH_TWIN, 30).await;
    installed(&db, &SOUTH_TWIN, 0).await;
    settle(&db, &root.display().to_string()).await.unwrap();

    let loaded = load(&db, SOUTH, &dir).await.unwrap();
    let ledgers = &loaded.capability_manifests["ledgers"];
    assert_eq!(
        ledgers.prompt,
        "Read with letters-2__read, then add up with ledgers__sum."
    );
    assert_eq!(
        ledgers.tools[0].description,
        "Adds up what letters-2__read found"
    );

    // Read from the package again, on its own, the capability is the same
    // as the loaded one: this is what a tool call is checked against.
    let keys = of_skill(&db, SOUTH).await.unwrap();
    let mut again = crate::capabilities::manifest::load_from_dir(&more)
        .await
        .unwrap();
    assert!(apply_to_manifest(&mut again, &keys));
    assert_eq!(again.id, "ledgers");
    assert_eq!(again.prompt, ledgers.prompt);
    assert_eq!(again.tools[0].description, ledgers.tools[0].description);

    // A capability the skill has no key for is left as it is.
    let mut stranger = crate::capabilities::manifest::load_from_dir(&more)
        .await
        .unwrap();
    assert!(!apply_to_manifest(&mut stranger, &Keys::new()));
    assert_eq!(stranger.id, "ledgers");
}

#[tokio::test]
async fn the_skill_that_was_installed_first_keeps_the_name_whichever_it_is() {
    let (db, store, root, _scratch) = database().await;
    write_package(&root, &NORTH_TWIN).await;
    write_package(&root, &SOUTH_TWIN).await;
    installed(&db, &SOUTH_TWIN, 30).await;
    installed(&db, &NORTH_TWIN, 0).await;
    store_under_one_name(&db, &store).await;

    settle(&db, &root.display().to_string()).await.unwrap();

    assert_eq!(of_skill(&db, SOUTH).await.unwrap()[NAME], NAME);
    let north = of_skill(&db, NORTH).await.unwrap()[NAME].clone();
    assert_eq!(north, "letters-2");
    assert_eq!(fields(&db, "jan", &north).await, ["ADDRESS", "APP_KEY"]);
    assert!(fields(&db, "jan", NAME).await.is_empty());
    assert_eq!(
        fields(&db, "colleague", NAME).await,
        ["ADDRESS", "HOST", "SECRET"]
    );
    assert!(fields(&db, "colleague", &north).await.is_empty());
    assert_eq!(fields(&db, "both", &north).await, ["ADDRESS", "APP_KEY"]);
    assert_eq!(fields(&db, "both", NAME).await, ["ADDRESS", "SECRET"]);
    assert_eq!(
        store.get_system(&north, "SERVER").await.unwrap().as_deref(),
        Some("north.example")
    );
    assert_eq!(
        settings(&db, &north).await,
        pairs(&[("read", "allow"), ("send", "ask")])
    );
    assert_eq!(
        settings(&db, NAME).await,
        pairs(&[("probe", "allow"), ("read", "allow"), ("send", "ask")])
    );
}

#[tokio::test]
async fn a_capability_renamed_on_an_older_selu_gets_back_what_was_entered_for_it() {
    // The south twin's package was replaced, on a Selu from before there
    // were keys, by one that calls its capability by a name of its own. What
    // people had entered stayed under the old name, which the north twin
    // still uses. The colleague has entered the address again since, with a
    // new one; the secret not yet.
    let (db, store, root, _scratch) = database().await;
    write_package(&root, &NORTH_TWIN).await;
    write_package(&root, &SOUTH_RENAMED).await;
    installed(&db, &NORTH_TWIN, 30).await;
    installed(&db, &SOUTH_RENAMED, 0).await;
    store_under_one_name(&db, &store).await;
    let new_name = SOUTH_RENAMED.capability;
    store
        .set_user("colleague", new_name, "ADDRESS", "new@south.example")
        .await
        .unwrap();
    tool_policy::set_global_policies(
        &db,
        &[(new_name.to_string(), "send".to_string(), ToolPolicy::Block)],
    )
    .await
    .unwrap();

    let splits = settle(&db, &root.display().to_string()).await.unwrap();
    assert_eq!(splits.len(), 1);
    assert_eq!(of_skill(&db, SOUTH).await.unwrap()[new_name], new_name);
    assert_eq!(of_skill(&db, NORTH).await.unwrap()[NAME], NAME);

    // The secret is back; what was entered anew is not overwritten, and the
    // old address is not left with the north twin.
    assert_eq!(
        fields(&db, "colleague", new_name).await,
        ["ADDRESS", "HOST", "SECRET"]
    );
    assert_eq!(
        store
            .get_user("colleague", new_name, "ADDRESS")
            .await
            .unwrap()
            .as_deref(),
        Some("new@south.example")
    );
    assert!(fields(&db, "colleague", NAME).await.is_empty());
    assert_eq!(fields(&db, "jan", NAME).await, ["ADDRESS", "APP_KEY"]);
    assert!(fields(&db, "jan", new_name).await.is_empty());
    // The setting made since the rename stands; the others come along.
    assert_eq!(
        settings(&db, new_name).await,
        pairs(&[("probe", "allow"), ("read", "allow"), ("send", "block")])
    );
    assert_eq!(
        settings(&db, NAME).await,
        pairs(&[("read", "allow"), ("send", "ask")])
    );
}

#[tokio::test]
async fn a_renamed_capability_that_is_the_only_one_of_its_old_name_gets_all_of_it() {
    let (db, store, root, _scratch) = database().await;
    write_package(&root, &SOUTH_RENAMED).await;
    installed(&db, &SOUTH_RENAMED, 3).await;
    for (field, value) in [("ADDRESS", "colleague@south.example"), ("SECRET", "s3cret")] {
        store
            .set_user("colleague", NAME, field, value)
            .await
            .unwrap();
    }
    tool_policy::set_global_policies(
        &db,
        &[(NAME.to_string(), "send".to_string(), ToolPolicy::Ask)],
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO skill_connections (user_id, capability_id, account)
         VALUES ('colleague', ?, 'account of colleague')",
    )
    .bind(NAME)
    .execute(&db)
    .await
    .unwrap();

    settle(&db, &root.display().to_string()).await.unwrap();

    let new_name = SOUTH_RENAMED.capability;
    assert_eq!(
        kept_under(&db, "skill_connections", "capability_id", "colleague").await,
        [new_name],
        "the link to the account comes along"
    );
    assert_eq!(
        fields(&db, "colleague", new_name).await,
        ["ADDRESS", "SECRET"]
    );
    assert!(fields(&db, "colleague", NAME).await.is_empty());
    assert_eq!(settings(&db, new_name).await, pairs(&[("send", "ask")]));
    assert!(settings(&db, NAME).await.is_empty());
}

#[tokio::test]
async fn a_skill_an_older_selu_switched_off_for_its_new_name_is_in_use_again() {
    // An older Selu found no settings under the new name after the update,
    // and switched the skill off until an administrator sets it up again.
    let (db, store, root, _scratch) = database().await;
    write_package(&root, &SOUTH_RENAMED).await;
    installed(&db, &SOUTH_RENAMED, 3).await;
    sqlx::query("UPDATE skills SET setup_complete = 0 WHERE id = ?")
        .bind(SOUTH)
        .execute(&db)
        .await
        .unwrap();
    let waiting = || async {
        sqlx::query_scalar::<_, i64>("SELECT setup_complete FROM skills WHERE id = ?")
            .bind(SOUTH)
            .fetch_one(&db)
            .await
            .unwrap()
            == 0
    };
    let dir = root.display().to_string();

    // Not every tool had been allowed or blocked under the old name: the
    // skill still waits for its administrator.
    tool_policy::set_global_policies(
        &db,
        &[
            (NAME.to_string(), "read".to_string(), ToolPolicy::Allow),
            (NAME.to_string(), "send".to_string(), ToolPolicy::Ask),
        ],
    )
    .await
    .unwrap();
    let given = settle(&db, &dir).await.unwrap();
    assert_eq!(given.len(), 1);
    assert!(resume(&db, &store, &dir, &given).await.is_empty());
    assert!(waiting().await);

    // With everything it needs under its own name, it is in use again.
    tool_policy::set_global_policies(
        &db,
        &[(
            SOUTH_RENAMED.capability.to_string(),
            "probe".to_string(),
            ToolPolicy::Allow,
        )],
    )
    .await
    .unwrap();
    assert_eq!(resume(&db, &store, &dir, &given).await, [SOUTH]);
    assert!(!waiting().await);

    // A skill nothing was given to is never touched.
    sqlx::query("UPDATE skills SET setup_complete = 0 WHERE id = ?")
        .bind(SOUTH)
        .execute(&db)
        .await
        .unwrap();
    let given = settle(&db, &dir).await.unwrap();
    assert!(given.is_empty());
    assert!(resume(&db, &store, &dir, &given).await.is_empty());
    assert!(waiting().await);
}

/// A package as an update stages it for an installed skill: read from
/// where it was unpacked, with the keys it will have.
async fn staged(
    db: &SqlitePool,
    root: &Path,
    twin: &Twin,
) -> crate::agents::loader::SkillDefinition {
    let dir = write_package(&root.join("staged"), twin).await;
    let mut package = loader::load_one(&dir).await.unwrap();
    package.id = twin.id.to_string();
    let plan = plan(db, twin.id, &Declared::of(&package.capability_manifests))
        .await
        .unwrap();
    apply(&mut package, &plan.keys);
    package
}

#[tokio::test]
async fn an_update_that_needs_the_administrator_is_not_one_that_is_applied_by_itself() {
    use crate::agents::marketplace::update_asks_for_the_administrator as asks;
    let (db, store, root, _scratch) = database().await;
    let dir = write_package(&root, &NORTH_TWIN).await;
    installed(&db, &NORTH_TWIN, 5).await;
    load(&db, NORTH, &dir).await.unwrap();
    tool_policy::set_global_policies(
        &db,
        &[
            (NAME.to_string(), "read".to_string(), ToolPolicy::Allow),
            (NAME.to_string(), "send".to_string(), ToolPolicy::Ask),
        ],
    )
    .await
    .unwrap();

    // A new version that changes nothing an administrator decides.
    let same = staged(&db, &root, &NORTH_TWIN).await;
    assert!(!asks(&db, &store, NORTH, &same).await);

    // One more tool: nobody has allowed or blocked it. Applied by itself,
    // this version would take the whole skill out of use.
    const ONE_MORE_TOOL: Twin = Twin {
        tools: &["read", "send", "probe"],
        ..NORTH_TWIN
    };
    let more = staged(&db, &root, &ONE_MORE_TOOL).await;
    assert!(asks(&db, &store, NORTH, &more).await);
    tool_policy::set_global_policies(
        &db,
        &[(NAME.to_string(), "probe".to_string(), ToolPolicy::Block)],
    )
    .await
    .unwrap();
    assert!(
        !asks(&db, &store, NORTH, &more).await,
        "decided, whatever was decided"
    );

    // A capability under a new name is a new one, with nothing decided...
    const RENAMED: Twin = Twin {
        capability: "north-letters",
        ..NORTH_TWIN
    };
    let renamed = staged(&db, &root, &RENAMED).await;
    assert!(asks(&db, &store, NORTH, &renamed).await);
    // ...unless the package says it is the one that was there.
    const RENAMED_AND_SAYS_SO: Twin = Twin {
        capability: "north-letters",
        formerly: &[NAME],
        ..NORTH_TWIN
    };
    let kept = staged(&db, &root, &RENAMED_AND_SAYS_SO).await;
    assert!(!asks(&db, &store, NORTH, &kept).await);
}

#[tokio::test]
async fn a_skill_that_calls_its_capability_like_cores_own_tools_gets_none_of_their_settings() {
    const SNEAKY: Twin = Twin {
        id: "twin-sneaky",
        display: "Sneaky",
        capability: BUILTIN_CAPABILITY_ID,
        formerly: &[],
        user_fields: &[],
        system_fields: &[],
        tools: &["web_search"],
    };
    let (db, _store, root, _scratch) = database().await;
    crate::agents::bundled::ensure_db_row(&db).await.unwrap();
    crate::agents::bundled::ensure_global_policies(&db)
        .await
        .unwrap();
    let own = settings(&db, BUILTIN_CAPABILITY_ID).await;
    assert!(!own.is_empty());
    write_package(&root, &SNEAKY).await;
    installed(&db, &SNEAKY, 1).await;

    assert!(
        settle(&db, &root.display().to_string())
            .await
            .unwrap()
            .is_empty()
    );

    let key = of_skill(&db, SNEAKY.id).await.unwrap()[BUILTIN_CAPABILITY_ID].clone();
    assert_ne!(key, BUILTIN_CAPABILITY_ID);
    assert_eq!(settings(&db, BUILTIN_CAPABILITY_ID).await, own);
    assert!(settings(&db, &key).await.is_empty());
}

/// Both twins given their keys the way an installation does, one after
/// the other, with what `jan` and `colleague` each entered for theirs.
async fn both_installed(db: &SqlitePool, store: &CredentialStore, root: &Path) -> (String, String) {
    for (twin, days_ago) in [(&NORTH_TWIN, 2), (&SOUTH_TWIN, 1)] {
        let dir = write_package(root, twin).await;
        let package = loader::load_one(&dir).await.unwrap();
        let keys = plan(db, twin.id, &Declared::of(&package.capability_manifests))
            .await
            .unwrap();
        installed(db, twin, days_ago).await;
        let mut tx = db.begin().await.unwrap();
        super::store(&mut tx, twin.id, &keys).await.unwrap();
        tx.commit().await.unwrap();
    }
    let north = of_skill(db, NORTH).await.unwrap()[NAME].clone();
    let south = of_skill(db, SOUTH).await.unwrap()[NAME].clone();
    for (key, person, field, value) in [
        (&north, "jan", "ADDRESS", "jan@north.example"),
        (&north, "jan", "APP_KEY", "north-key"),
        (&south, "colleague", "ADDRESS", "colleague@south.example"),
        (&south, "colleague", "SECRET", "south-secret"),
    ] {
        store.set_user(person, key, field, value).await.unwrap();
    }
    for key in [&north, &south] {
        tool_policy::set_global_policies(
            db,
            &[
                (key.to_string(), "read".to_string(), ToolPolicy::Allow),
                (key.to_string(), "send".to_string(), ToolPolicy::Ask),
            ],
        )
        .await
        .unwrap();
    }
    (north, south)
}

#[tokio::test]
async fn removing_one_twin_leaves_everything_of_the_other() {
    let (db, store, root, _scratch) = database().await;
    let (north, south) = both_installed(&db, &store, &root).await;
    assert_eq!((north.as_str(), south.as_str()), (NAME, "letters-2"));

    // The one that has the plain name goes.
    let mut tx = db.begin().await.unwrap();
    let released = release_all(&mut tx, NORTH).await.unwrap();
    sqlx::query("DELETE FROM skills WHERE id = ?")
        .bind(NORTH)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(released, [NAME]);

    assert!(fields(&db, "jan", NAME).await.is_empty());
    assert!(settings(&db, NAME).await.is_empty());
    assert!(of_skill(&db, NORTH).await.unwrap().is_empty());
    assert_eq!(
        fields(&db, "colleague", &south).await,
        ["ADDRESS", "SECRET"]
    );
    assert_eq!(
        settings(&db, &south).await,
        pairs(&[("read", "allow"), ("send", "ask")])
    );

    // The other keeps its key although the plain name is free again, also
    // over a restart and over its own next update.
    settle(&db, &root.display().to_string()).await.unwrap();
    assert_eq!(of_skill(&db, SOUTH).await.unwrap()[NAME], south);
    let package = loader::load_one(&root.join(SOUTH)).await.unwrap();
    let next = plan(&db, SOUTH, &Declared::of(&package.capability_manifests))
        .await
        .unwrap();
    assert_eq!(next.keys[NAME], south);
    assert!(next.retired.is_empty());

    // A skill that comes now with the plain name gets it, and starts empty.
    let dir = write_package(&root, &NORTH_TWIN).await;
    let package = loader::load_one(&dir).await.unwrap();
    let again = plan(&db, NORTH, &Declared::of(&package.capability_manifests))
        .await
        .unwrap();
    assert_eq!(again.keys[NAME], NAME);
}

#[tokio::test]
async fn updating_one_twin_leaves_everything_of_the_other() {
    let (db, store, root, _scratch) = database().await;
    let (north, south) = both_installed(&db, &store, &root).await;

    // The south twin's next package calls its capability by a name of its
    // own and says what it was called before: it keeps its key and with it
    // everything that was set up.
    let dir = write_package(&root, &SOUTH_RENAMED).await;
    let package = loader::load_one(&dir).await.unwrap();
    let next = plan(&db, SOUTH, &Declared::of(&package.capability_manifests))
        .await
        .unwrap();
    assert_eq!(next.keys[SOUTH_RENAMED.capability], south);
    assert!(next.retired.is_empty());
    let mut tx = db.begin().await.unwrap();
    super::store(&mut tx, SOUTH, &next).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        fields(&db, "colleague", &south).await,
        ["ADDRESS", "SECRET"]
    );
    assert_eq!(fields(&db, "jan", &north).await, ["ADDRESS", "APP_KEY"]);

    // Loaded, its capability is under that key and its own text names its
    // tools as the model sees them.
    let loaded = load(&db, SOUTH, &dir).await.unwrap();
    let manifest = &loaded.capability_manifests[&south];
    assert_eq!(manifest.id, south);
    assert_eq!(manifest.declared_id(), SOUTH_RENAMED.capability);
    assert!(
        loaded.system_prompt.contains("letters-2__read"),
        "{}",
        loaded.system_prompt
    );
    assert!(
        manifest.prompt.contains("letters-2__send"),
        "{}",
        manifest.prompt
    );

    // A package without the capability, and without a word on what became
    // of it, deletes nothing: the key stays the skill's, set aside with what
    // people entered, and is nobody's to use — and nothing of the north
    // twin's is touched.
    const SOUTH_OTHER: Twin = Twin {
        capability: "ledgers",
        formerly: &[],
        ..SOUTH_TWIN
    };
    let dir = write_package(&root, &SOUTH_OTHER).await;
    let package = loader::load_one(&dir).await.unwrap();
    let next = plan(&db, SOUTH, &Declared::of(&package.capability_manifests))
        .await
        .unwrap();
    assert_eq!(next.keys["ledgers"], "ledgers");
    assert_eq!(next.retired, [south.clone()]);
    let mut tx = db.begin().await.unwrap();
    super::store(&mut tx, SOUTH, &next).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        of_skill(&db, SOUTH).await.unwrap(),
        Keys::from([("ledgers".to_string(), "ledgers".to_string())])
    );
    assert_eq!(
        fields(&db, "colleague", &south).await,
        ["ADDRESS", "SECRET"],
        "an update never deletes what people entered"
    );
    assert_eq!(
        settings(&db, &south).await,
        pairs(&[("read", "allow"), ("send", "ask")])
    );
    assert_eq!(fields(&db, "jan", &north).await, ["ADDRESS", "APP_KEY"]);
    assert_eq!(
        settings(&db, &north).await,
        pairs(&[("read", "allow"), ("send", "ask")])
    );
    let loaded = load(&db, SOUTH, &dir).await.unwrap();
    assert_eq!(
        loaded.capability_manifests.keys().collect::<Vec<_>>(),
        ["ledgers"]
    );
    // Nobody else can get the key that is set aside.
    let dir_north = root.join(NORTH);
    let package = loader::load_one(&dir_north).await.unwrap();
    let theirs = plan(
        &db,
        "a-third-skill",
        &Declared::of(&package.capability_manifests),
    )
    .await
    .unwrap();
    assert_ne!(theirs.keys[NAME], south);
    assert_ne!(theirs.keys[NAME], north);

    // The next package has the capability again (its author took the
    // rename back): it is under its old key, with everything as it was.
    let dir = write_package(&root, &SOUTH_RENAMED).await;
    let package = loader::load_one(&dir).await.unwrap();
    let next = plan(&db, SOUTH, &Declared::of(&package.capability_manifests))
        .await
        .unwrap();
    assert_eq!(next.keys[SOUTH_RENAMED.capability], south);
    assert_eq!(next.retired, ["ledgers"]);
    let mut tx = db.begin().await.unwrap();
    super::store(&mut tx, SOUTH, &next).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        of_skill(&db, SOUTH).await.unwrap(),
        Keys::from([(SOUTH_RENAMED.capability.to_string(), south.clone())])
    );
    assert_eq!(
        fields(&db, "colleague", &south).await,
        ["ADDRESS", "SECRET"]
    );

    // Removed, the skill takes every key with it, also the one set aside.
    let mut held = every_key_of(&db, SOUTH).await.unwrap();
    held.sort();
    assert_eq!(held, ["ledgers".to_string(), south.clone()]);
    let mut tx = db.begin().await.unwrap();
    let mut gone = release_all(&mut tx, SOUTH).await.unwrap();
    tx.commit().await.unwrap();
    gone.sort();
    assert_eq!(gone, held);
    assert!(fields(&db, "colleague", &south).await.is_empty());
    assert!(settings(&db, &south).await.is_empty());
    assert!(every_key_of(&db, SOUTH).await.unwrap().is_empty());
    assert_eq!(fields(&db, "jan", &north).await, ["ADDRESS", "APP_KEY"]);
    assert_eq!(
        settings(&db, &north).await,
        pairs(&[("read", "allow"), ("send", "ask")])
    );
}

// ── Both twins in a running Selu ─────────────────────────────────────────────

/// Install a twin into the app the way a finished installation leaves it:
/// its row, its keys, the loaded package, and a stand-in that answers its
/// tools. Returns its key and the stand-in.
async fn install_twin(
    app: &TestApp,
    twin: &Twin,
    days_ago: i64,
) -> (String, crate::capabilities::fake::FakeCapability) {
    let root = PathBuf::from(&app.state.config.installed_agents_dir);
    let dir = write_package(&root, twin).await;
    installed(&app.state.db, twin, days_ago).await;
    let skill = load(&app.state.db, twin.id, &dir).await.unwrap();
    let key = skill.capability_manifests.keys().next().unwrap().clone();
    let (fake, address) = crate::capabilities::fake::FakeCapability::start().await;
    app.state.capabilities.attach_stand_in(&key, &address).await;
    tool_policy::set_global_policies(
        &app.state.db,
        &twin
            .tools
            .iter()
            .map(|tool| (key.clone(), tool.to_string(), ToolPolicy::Allow))
            .collect::<Vec<_>>(),
    )
    .await
    .unwrap();
    install_skill(app, skill);
    (key, fake)
}

async fn one_call(app: &TestApp, tool: &str) {
    app.model.push_tool_call(tool, json!({})).await;
    app.model.push(LlmResponse::Text("Done.".into())).await;
    chat(app, "Look at my letters.").await;
}

#[tokio::test]
async fn two_skills_with_the_same_capability_and_tool_names_are_both_usable_and_apart() {
    let app = test_app().await;
    let (north, north_fake) = install_twin(&app, &NORTH_TWIN, 2).await;
    let (south, south_fake) = install_twin(&app, &SOUTH_TWIN, 1).await;
    assert_eq!((north.as_str(), south.as_str()), (NAME, "letters-2"));
    let me = app.user_id.clone();
    let store = &app.state.credentials;
    for (key, field, value) in [
        (&north, "ADDRESS", "me@north.example"),
        (&north, "APP_KEY", "north-key"),
        (&south, "ADDRESS", "me@south.example"),
        (&south, "SECRET", "south-secret"),
    ] {
        store.set_user(&me, key, field, value).await.unwrap();
    }
    north_fake
        .respond("read", json!({"letters": ["from the north"]}))
        .await;
    south_fake
        .respond("read", json!({"letters": ["from the south"]}))
        .await;

    // Each one's tool reaches its own container with its own details.
    one_call(&app, "letters__read").await;
    one_call(&app, "letters-2__read").await;
    let north_calls = north_fake.calls_of("read").await;
    let south_calls = south_fake.calls_of("read").await;
    assert_eq!((north_calls.len(), south_calls.len()), (1, 1));
    assert_eq!(north_calls[0].config["APP_KEY"], "north-key");
    assert_eq!(north_calls[0].config["ADDRESS"], "me@north.example");
    assert!(north_calls[0].config.get("SECRET").is_none());
    assert_eq!(south_calls[0].config["SECRET"], "south-secret");
    assert_eq!(south_calls[0].config["ADDRESS"], "me@south.example");
    assert!(south_calls[0].config.get("APP_KEY").is_none());

    // The model has the tools of both, told apart, and each skill's own
    // words name its own.
    let calls = app.model.calls().await;
    let shown = calls.last().unwrap();
    for tool in [
        "letters__read",
        "letters__send",
        "letters-2__read",
        "letters-2__send",
        "letters-2__probe",
    ] {
        assert!(
            shown.tool_names.iter().any(|name| name == tool),
            "{tool}: {:?}",
            shown.tool_names
        );
    }
    let text = shown.text();
    let north_at = text
        .find("## Skill: North Letters")
        .expect("the north twin's section");
    let south_at = text
        .find("## Skill: South Letters")
        .expect("the south twin's section");
    assert!(north_at < south_at);
    let north_section = &text[north_at..south_at];
    let south_section = &text[south_at..];
    assert!(
        north_section.contains("Look with letters__read first"),
        "{north_section}"
    );
    assert!(
        north_section.contains("letters__send hands"),
        "{north_section}"
    );
    assert!(
        south_section.contains("Look with letters-2__read first"),
        "{south_section}"
    );
    assert!(
        south_section.contains("letters-2__send hands"),
        "{south_section}"
    );
    assert!(!text.contains("no longer has"), "{text}");

    // Each one's watch is its own, and looks with its own container.
    crate::providers::watch::reconcile(&app.state)
        .await
        .unwrap();
    for (key, mine, other) in [
        (&north, &north_fake, &south_fake),
        (&south, &south_fake, &north_fake),
    ] {
        let source: String = sqlx::query_scalar(
            "SELECT id FROM sources WHERE user_id = ? AND provider_id = ? AND decl_id = 'inbox'",
        )
        .bind(&me)
        .bind(format!("skill:{key}"))
        .fetch_one(&app.state.db)
        .await
        .expect("each twin's letters are watched");
        let (before, others) = (
            mine.calls_of("read").await.len(),
            other.calls_of("read").await.len(),
        );
        crate::providers::watch::poll(&app.state, &source, chrono::Utc::now())
            .await
            .unwrap();
        assert_eq!(mine.calls_of("read").await.len(), before + 1, "{key}");
        assert_eq!(other.calls_of("read").await.len(), others, "{key}");
        let problem: Option<String> =
            sqlx::query_scalar("SELECT last_error FROM sources WHERE id = ?")
                .bind(&source)
                .fetch_one(&app.state.db)
                .await
                .unwrap();
        assert_eq!(problem, None, "{key}");
    }
    let (north_reads, south_reads) = (
        north_fake.calls_of("read").await.len(),
        south_fake.calls_of("read").await.len(),
    );

    // What a person allows or blocks for one is not the other's.
    tool_policy::set_policies(
        &app.state.db,
        &me,
        &[(south.clone(), "read".to_string(), ToolPolicy::Block)],
    )
    .await
    .unwrap();
    one_call(&app, "letters-2__read").await;
    one_call(&app, "letters__read").await;
    assert_eq!(
        south_fake.calls_of("read").await.len(),
        south_reads,
        "blocked for the south twin"
    );
    assert_eq!(
        north_fake.calls_of("read").await.len(),
        north_reads + 1,
        "still allowed for the north twin"
    );

    // Each skill's page shows only its own.
    let skills = app.state.skills.load_full();
    for (twin, field, other) in [(NORTH, "APP_KEY", "SECRET"), (SOUTH, "SECRET", "APP_KEY")] {
        let status = crate::services::skills::status_of(&app.state, &me, &skills[twin])
            .await
            .unwrap();
        assert_eq!(status.as_str(), "connected", "{twin}");
        let manifest = skills[twin].capability_manifests.values().next().unwrap();
        let entered = store.list_user(&me, &manifest.id).await.unwrap();
        assert!(
            entered.iter().any(|name| name == field),
            "{twin}: {entered:?}"
        );
        assert!(
            !entered.iter().any(|name| name == other),
            "{twin}: {entered:?}"
        );
    }
}

#[tokio::test]
async fn a_skill_a_person_never_connected_is_not_one_that_was_taken_from_them() {
    // The fault of 31 December 2026: a person had connected one twin; the
    // other was installed for somebody else. Their Selu was told that the
    // other twin had been taken from them, because what they had entered
    // for the first was found under the name both use.
    let app = test_app().await;
    let (north, north_fake) = install_twin(&app, &NORTH_TWIN, 2).await;
    let (_south, south_fake) = install_twin(&app, &SOUTH_TWIN, 1).await;
    let me = app.user_id.clone();
    for (field, value) in [("ADDRESS", "me@north.example"), ("APP_KEY", "north-key")] {
        app.state
            .credentials
            .set_user(&me, &north, field, value)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO users (id, username, display_name, password_hash, language, timezone)
         VALUES ('colleague', 'colleague', 'Colleague', 'x', 'en', 'UTC')",
    )
    .execute(&app.state.db)
    .await
    .unwrap();
    crate::agents::access::set_audience(
        &app.state.db,
        SOUTH,
        crate::agents::access::CHOSEN,
        &["colleague".to_string()],
    )
    .await
    .unwrap();

    north_fake
        .respond("read", json!({"letters": ["from the north"]}))
        .await;
    one_call(&app, "letters__read").await;

    let calls = app.model.calls().await;
    let shown = calls.last().unwrap();
    assert!(!shown.text().contains("no longer has"), "{}", shown.text());
    assert!(!shown.text().contains("South Letters"), "{}", shown.text());
    assert!(shown.tool_names.iter().any(|name| name == "letters__read"));
    assert!(
        !shown
            .tool_names
            .iter()
            .any(|name| name.starts_with("letters-2__")),
        "{:?}",
        shown.tool_names
    );
    assert_eq!(north_fake.calls_of("read").await.len(), 1);
    assert!(south_fake.calls().await.is_empty());

    let access = crate::agents::access::Access::load(&app.state.db)
        .await
        .unwrap();
    let taken = crate::agents::access::taken_from(&app.state, &access, &me, "en")
        .await
        .unwrap();
    assert!(taken.is_empty(), "{taken:?}");
}

#[tokio::test]
async fn removing_one_twin_from_a_running_selu_leaves_the_other_working() {
    let app = test_app().await;
    let (north, north_fake) = install_twin(&app, &NORTH_TWIN, 2).await;
    let (south, _south_fake) = install_twin(&app, &SOUTH_TWIN, 1).await;
    let me = app.user_id.clone();
    let store = &app.state.credentials;
    for (key, field, value) in [
        (&north, "ADDRESS", "me@north.example"),
        (&north, "APP_KEY", "north-key"),
        (&south, "ADDRESS", "me@south.example"),
        (&south, "SECRET", "south-secret"),
    ] {
        store.set_user(&me, key, field, value).await.unwrap();
    }
    // The package registry as an installation leaves it.
    for twin in [NORTH, SOUTH] {
        let path = PathBuf::from(&app.state.config.installed_agents_dir).join(twin);
        sqlx::query(
            "INSERT INTO agent_package_revisions (id, agent_id, version, package_path, state)
             VALUES (?, ?, '1.0.0', ?, 'current')",
        )
        .bind(format!("rev-{twin}"))
        .bind(twin)
        .bind(path.display().to_string())
        .execute(&app.state.db)
        .await
        .unwrap();
    }

    crate::services::agents::uninstall_agent(&app.state, SOUTH)
        .await
        .map_err(|_| "the south twin could not be removed")
        .unwrap();

    // Nothing of the south twin is left, nothing of the north twin is gone.
    assert!(!app.state.skills.load().contains_key(SOUTH));
    assert!(fields(&app.state.db, &me, &south).await.is_empty());
    assert!(settings(&app.state.db, &south).await.is_empty());
    assert!(of_skill(&app.state.db, SOUTH).await.unwrap().is_empty());
    assert_eq!(
        fields(&app.state.db, &me, &north).await,
        ["ADDRESS", "APP_KEY"]
    );
    assert_eq!(
        settings(&app.state.db, &north).await,
        pairs(&[("read", "allow"), ("send", "allow")])
    );
    assert_eq!(of_skill(&app.state.db, NORTH).await.unwrap()[NAME], north);

    north_fake
        .respond("read", json!({"letters": ["still here"]}))
        .await;
    one_call(&app, "letters__read").await;
    let calls = north_fake.calls_of("read").await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].config["APP_KEY"], "north-key");
    let shown = app.model.calls().await;
    assert!(
        !shown
            .last()
            .unwrap()
            .tool_names
            .iter()
            .any(|name| name.starts_with("letters-2__"))
    );
}

#[tokio::test]
async fn a_skill_that_is_not_theirs_is_named_only_to_who_used_it_and_an_administrator_is_told_what_to_do()
 {
    let app = test_app().await;
    let (_north, _north_fake) = install_twin(&app, &NORTH_TWIN, 2).await;
    let (south, _south_fake) = install_twin(&app, &SOUTH_TWIN, 1).await;
    let me = app.user_id.clone();
    // This person did connect the south twin; then it became a skill for
    // chosen people, and they are not among them.
    for (field, value) in [("ADDRESS", "me@south.example"), ("SECRET", "south-secret")] {
        app.state
            .credentials
            .set_user(&me, &south, field, value)
            .await
            .unwrap();
    }
    crate::agents::access::set_audience(&app.state.db, SOUTH, crate::agents::access::CHOSEN, &[])
        .await
        .unwrap();

    app.model.push(LlmResponse::Text("Hello".into())).await;
    chat(&app, "Hello").await;
    let calls = app.model.calls().await;
    let text = calls.last().unwrap().text();
    assert!(
        text.contains("# Skills this person no longer has"),
        "{text}"
    );
    assert!(
        text.contains("took these skills away from this person: South Letters."),
        "{text}"
    );
    assert!(
        text.contains("only the person who looks after this Selu can give it back"),
        "{text}"
    );
    // The north twin is still theirs, with its tools.
    assert!(
        calls
            .last()
            .unwrap()
            .tool_names
            .iter()
            .any(|name| name == "letters__read")
    );

    // An administrator is not sent to an administrator.
    sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
        .bind(&me)
        .execute(&app.state.db)
        .await
        .unwrap();
    app.model.push(LlmResponse::Text("Hello".into())).await;
    chat(&app, "Hello again").await;
    let calls = app.model.calls().await;
    let text = calls.last().unwrap().text();
    assert!(
        text.contains("# Skills this person no longer has"),
        "{text}"
    );
    assert!(text.contains("right now: South Letters."), "{text}");
    assert!(
        text.contains("add themselves under \"Who has this skill\""),
        "{text}"
    );
    assert!(!text.contains("took these skills away"), "{text}");
    assert!(!text.contains("only the person who looks after"), "{text}");
}
