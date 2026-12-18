//! What the Selu puts on the phone's Lock Screen of its own accord: when
//! to leave (`leave_by`) and something under way the user cares about
//! (`watching`). These are the only things the server puts on a Lock
//! Screen: a run that answers a question shows nothing there.
//!
//! A hint, never the truth: the card and the chat say the same and stay
//! right when the push service is slow or the phone is off. The server
//! starts an activity through the token a phone gave for that; the phone
//! then hands over the activity's own token, through which it is updated
//! and ended. A token can arrive after something changed, so every pass of
//! the upkeep tells each running activity what it has not been told yet.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use crate::devices::registry as devices;
use crate::notifications::relay::{Protocol, Push, PushType, RelayOutcome, SignedPush};
use crate::services::timestamps::{parse_utc, to_rfc3339_utc};
use crate::state::AppState;

pub const KINDS: &[&str] = &["leave_by", "watching"];
/// The phone's system ends an activity after eight hours whatever is asked.
const LONGEST_HOURS: i64 = 8;
/// How long it stays after its moment has passed.
const LINGER_MINUTES: i64 = 20;
/// The user is not shown more than this many at once.
const MOST_AT_ONCE: i64 = 2;
/// This close to its moment (and after it), a change is told at once.
const CLOSE_MINUTES: i64 = 15;
/// "Time to go" is only said aloud this soon after the moment: a phone that
/// hears of it later is shown it, without being lit up for old news.
const SAID_WITHIN_MINUTES: i64 = 5;

#[derive(Debug, Clone, PartialEq)]
pub struct Activity {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub detail: Option<String>,
    pub until: Option<DateTime<Utc>>,
    pub card_id: Option<String>,
    pub ended_at: Option<DateTime<Utc>>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Not one of `KINDS`, or no title.
    Invalid,
    /// `leave_by` needs the moment to leave, and it must lie ahead.
    NeedsAMoment,
    /// No phone of the user can show this (none paired, too old, or the
    /// user switched it off).
    NoPhone,
    TooMany,
    NotFound,
}

pub struct New<'a> {
    pub kind: &'a str,
    pub title: &'a str,
    pub detail: Option<&'a str>,
    pub until: Option<DateTime<Utc>>,
    pub card_id: Option<&'a str>,
}

#[derive(Default)]
pub struct Change<'a> {
    pub title: Option<&'a str>,
    pub detail: Option<&'a str>,
    pub until: Option<DateTime<Utc>>,
    pub end: bool,
}

fn one_line(text: &str, max_chars: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max_chars)
        .collect()
}

fn seconds(moment: Option<DateTime<Utc>>) -> Value {
    moment.map_or(Value::Null, |moment| json!(moment.timestamp() as f64))
}

/// How things stand, as the app's `SeluActivityAttributes.ContentState` reads it.
fn content_state(activity: &Activity) -> Value {
    json!({
        "title": activity.title,
        "detail": activity.detail,
        "until": seconds(activity.until),
        "endedAt": seconds(activity.ended_at),
    })
}

pub fn start_payload(activity: &Activity, selu_name: &str, now: i64) -> Value {
    json!({
        "aps": {
            "timestamp": now,
            "event": "start",
            "attributes-type": "SeluActivityAttributes",
            "attributes": {
                "activityId": activity.id, "kind": activity.kind, "cardId": activity.card_id,
            },
            "content-state": content_state(activity),
            "alert": { "title": selu_name, "body": activity.title },
        }
    })
}

/// An update, or the end when the activity is over.
pub fn state_payload(activity: &Activity, now: i64) -> Value {
    let mut aps = json!({
        "timestamp": now,
        "event": if activity.ended_at.is_some() { "end" } else { "update" },
        "content-state": content_state(activity),
    });
    if activity.ended_at.is_some() {
        // Off the Lock Screen a little later, not at once.
        aps["dismissal-date"] = json!(now + 5 * 60);
    }
    json!({ "aps": aps })
}

/// What lights the screen when the moment to leave has come: an `alert` on
/// the update, in the user's language. With a sound only when `aloud`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimeToGo {
    pub title: String,
    pub body: String,
    pub aloud: bool,
}

/// The update that says the moment has come, with the alert on it.
pub fn time_to_go_payload(activity: &Activity, said: &TimeToGo, now: i64) -> Value {
    let mut payload = state_payload(activity, now);
    let mut alert = json!({ "title": said.title, "body": said.body });
    if said.aloud {
        alert["sound"] = json!("default");
    }
    payload["aps"]["alert"] = alert;
    payload
}

/// Whether "time to go" may make a sound. The same policy as for a card:
/// during quiet hours and while a phone says not to disturb it arrives
/// without one, unless the card it is about is one that gets through then.
fn aloud(in_quiet_hours: bool, focus_on: bool, card_is_critical: bool) -> bool {
    card_is_critical || !(in_quiet_hours || focus_on)
}

async fn time_to_go(
    state: &AppState,
    user_id: &str,
    activity: &Activity,
    card_importance: Option<i64>,
    now: DateTime<Utc>,
) -> Result<TimeToGo> {
    use crate::proactive::delivery;
    let db = &state.db;
    let policy = delivery::Policy::for_user(db, user_id).await;
    let tz = crate::proactive::user_time_zone(db, user_id).await;
    let moment = delivery::load_state(db, user_id, "", tz, now, &policy).await?;
    let language = crate::i18n::user_language(db, user_id).await;
    Ok(TimeToGo {
        title: crate::i18n::t(&language, "lock_screen.time_to_go").to_string(),
        body: activity.title.clone(),
        aloud: aloud(
            policy.in_quiet_hours(moment.local_minute),
            moment.focus_on,
            card_importance.is_some_and(|importance| importance >= policy.critical_from),
        ),
    })
}

/// Whether an update has to reach the phone at once. Most do not: they keep
/// the picture current and may arrive when the phone finds it convenient,
/// which also keeps them out of the hourly allowance the phone's system
/// gives to pushes sent as "now". Two things cannot wait: a moment that is
/// close or has come (a countdown that is off by minutes is of no use, and
/// "time to go" is the whole point), and anything about a card the Selu
/// judged to matter right now.
fn cannot_wait(activity: &Activity, card_urgency: Option<&str>, now: DateTime<Utc>) -> bool {
    let close = activity
        .until
        .is_some_and(|until| until - now <= Duration::minutes(CLOSE_MINUTES));
    close || card_urgency == Some("now")
}

async fn load(db: &SqlitePool, user_id: &str, id: &str) -> Result<Option<Activity>> {
    let row = sqlx::query!(
        r#"SELECT id as "id!", kind, title, detail, until_at, card_id, ended_at, created_at
           FROM selu_activities WHERE id = ? AND user_id = ?"#,
        id,
        user_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| Activity {
        id: row.id,
        kind: row.kind,
        title: row.title,
        detail: row.detail,
        until: row.until_at.as_deref().and_then(|at| parse_utc(at).ok()),
        card_id: row.card_id,
        ended_at: row.ended_at.as_deref().and_then(|at| parse_utc(at).ok()),
        created_at: parse_utc(&row.created_at).unwrap_or_else(|_| Utc::now()),
    }))
}

async fn push(
    state: &AppState,
    token: &str,
    environment: String,
    urgent: bool,
    payload: Value,
) -> RelayOutcome {
    state
        .push_relay
        .send(&Push::V2(SignedPush {
            device_token: token.to_string(),
            environment,
            push_type: PushType::LiveActivity,
            category: None,
            interruption: None,
            collapse_id: None,
            urgent,
            payload,
        }))
        .await
}

/// Show something on the user's phones. Returns the activity and on how
/// many phones it was started.
pub async fn start(
    state: &AppState,
    user_id: &str,
    new: &New<'_>,
    now: DateTime<Utc>,
) -> Result<Result<(Activity, usize), Refused>> {
    let title = one_line(new.title, 80);
    if !KINDS.contains(&new.kind) || title.is_empty() {
        return Ok(Err(Refused::Invalid));
    }
    if new.kind == "leave_by" && new.until.is_none_or(|until| until <= now) {
        return Ok(Err(Refused::NeedsAMoment));
    }
    if state.push_relay.protocol() != Protocol::V2
        || !crate::notifications::settings::push_enabled(&state.db).await
    {
        return Ok(Err(Refused::NoPhone));
    }
    let starters = devices::selu_activity_starters(&state.db, user_id).await?;
    if starters.is_empty() {
        return Ok(Err(Refused::NoPhone));
    }
    let open = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM selu_activities WHERE user_id = ? AND ended_at IS NULL",
        user_id
    )
    .fetch_one(&state.db)
    .await?;
    if open >= MOST_AT_ONCE {
        return Ok(Err(Refused::TooMany));
    }
    // Only a card of this user can be opened from it.
    let card_id = match new.card_id {
        Some(card_id) => crate::proactive::cards::get(&state.db, user_id, card_id)
            .await?
            .map(|card| card.id),
        None => None,
    };
    let id = Uuid::new_v4().to_string();
    let detail = new
        .detail
        .map(|detail| one_line(detail, 120))
        .filter(|detail| !detail.is_empty());
    let until_at = new.until.map(to_rfc3339_utc);
    let created_at = to_rfc3339_utc(now);
    sqlx::query!(
        "INSERT INTO selu_activities (id, user_id, kind, title, detail, until_at, card_id, created_at, updated_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        user_id,
        new.kind,
        title,
        detail,
        until_at,
        card_id,
        created_at,
        created_at
    )
    .execute(&state.db)
    .await?;
    let activity = load(&state.db, user_id, &id)
        .await?
        .ok_or_else(|| anyhow::anyhow!("the activity just written is not there"))?;

    let selu_name = crate::persona::load_or_default(&state.db, user_id)
        .await
        .name;
    let payload = start_payload(&activity, &selu_name, now.timestamp());
    let mut shown = 0;
    for starter in starters {
        match push(
            state,
            &starter.start_token,
            starter.environment,
            // The start is always sent as "now".
            false,
            payload.clone(),
        )
        .await
        {
            RelayOutcome::Delivered => shown += 1,
            RelayOutcome::Unregistered => {
                devices::forget_selu_activity_start_token(
                    &state.db,
                    &starter.device_id,
                    &starter.start_token,
                )
                .await?;
            }
            RelayOutcome::Refused(code) | RelayOutcome::Failed(code) => {
                tracing::debug!(code, "A phone could not be asked to show this");
            }
        }
    }
    if shown == 0 {
        // Nothing is showing: there is nothing to keep up to date.
        sqlx::query!("DELETE FROM selu_activities WHERE id = ?", id)
            .execute(&state.db)
            .await?;
        return Ok(Err(Refused::NoPhone));
    }
    Ok(Ok((activity, shown)))
}

/// Change what an activity says, or end it.
pub async fn change(
    state: &AppState,
    user_id: &str,
    id: &str,
    change: &Change<'_>,
    now: DateTime<Utc>,
) -> Result<Result<Activity, Refused>> {
    let Some(current) = load(&state.db, user_id, id)
        .await?
        .filter(|a| a.ended_at.is_none())
    else {
        return Ok(Err(Refused::NotFound));
    };
    let title = change
        .title
        .map(|title| one_line(title, 80))
        .filter(|title| !title.is_empty())
        .unwrap_or(current.title);
    let detail = match change.detail {
        Some(detail) => Some(one_line(detail, 120)).filter(|detail| !detail.is_empty()),
        None => current.detail,
    };
    let until_at = change.until.or(current.until).map(to_rfc3339_utc);
    let now_text = to_rfc3339_utc(now);
    let ended_at = change.end.then(|| now_text.clone());
    sqlx::query!(
        "UPDATE selu_activities SET title = ?1, detail = ?2, until_at = ?3, ended_at = ?4, updated_at = ?5,
                reached_at = CASE WHEN ?3 IS NOT NULL AND ?3 > ?5 THEN NULL ELSE reached_at END
         WHERE id = ?6",
        title,
        detail,
        until_at,
        ended_at,
        now_text,
        id
    )
    .execute(&state.db)
    .await?;
    tell_phones(state, now).await?;
    Ok(load(&state.db, user_id, id).await?.ok_or(Refused::NotFound))
}

/// End what has had its moment, and tell every running activity what it
/// has not been told yet. Run on a timer and after every change.
pub async fn upkeep(state: &AppState, now: DateTime<Utc>) -> Result<()> {
    let now_text = to_rfc3339_utc(now);
    let lingered = to_rfc3339_utc(now - Duration::minutes(LINGER_MINUTES));
    let longest = to_rfc3339_utc(now - Duration::hours(LONGEST_HOURS));
    sqlx::query!(
        "UPDATE selu_activities SET ended_at = ?1, updated_at = ?1
         WHERE ended_at IS NULL AND ((until_at IS NOT NULL AND until_at <= ?2) OR created_at <= ?3)",
        now_text,
        lingered,
        longest
    )
    .execute(&state.db)
    .await?;
    // Its moment has come: the phone is told once, so that what it shows
    // can change from counting down to "time to go".
    sqlx::query!(
        "UPDATE selu_activities SET reached_at = ?1, updated_at = ?1
         WHERE ended_at IS NULL AND reached_at IS NULL AND until_at IS NOT NULL AND until_at <= ?1",
        now_text
    )
    .execute(&state.db)
    .await?;
    tell_phones(state, now).await?;
    // Long over and told (or never shown): nothing to remember.
    let day_ago = to_rfc3339_utc(now - Duration::hours(24));
    sqlx::query!(
        "DELETE FROM selu_activities WHERE ended_at IS NOT NULL AND ended_at <= ?",
        day_ago
    )
    .execute(&state.db)
    .await?;
    Ok(())
}

async fn tell_phones(state: &AppState, now: DateTime<Utc>) -> Result<()> {
    if state.push_relay.protocol() != Protocol::V2 {
        return Ok(());
    }
    let said_since = to_rfc3339_utc(now - Duration::minutes(SAID_WITHIN_MINUTES));
    // The start carried how things stood when the activity was made.
    let behind = sqlx::query!(
        r#"SELECT l.device_id as "device_id!", l.push_token as "token!", d.push_env,
                  s.id as "id!", s.user_id as "user_id!",
                  (s.kind = 'leave_by' AND s.ended_at IS NULL AND s.reached_at IS NOT NULL
                   AND COALESCE(l.told_at, s.created_at) < s.reached_at
                   AND s.reached_at >= ?) as "moment_has_come!: bool"
           FROM live_activities l
           JOIN selu_activities s ON s.id = l.run_id
           JOIN devices d ON d.id = l.device_id
           WHERE d.revoked_at IS NULL AND COALESCE(l.told_at, s.created_at) < s.updated_at"#,
        said_since
    )
    .fetch_all(&state.db)
    .await?;
    let now_text = to_rfc3339_utc(now);
    for row in behind {
        let Some(activity) = load(&state.db, &row.user_id, &row.id).await? else {
            continue;
        };
        let environment = devices::push_environment(row.push_env.as_deref());
        let card = match &activity.card_id {
            Some(card_id) => crate::proactive::cards::get(&state.db, &row.user_id, card_id).await?,
            None => None,
        };
        let card_urgency = card.as_ref().map(|card| card.urgency.as_str());
        let urgent = cannot_wait(&activity, card_urgency, now);
        let payload = if row.moment_has_come {
            let importance = card.as_ref().map(|card| card.importance);
            let said = time_to_go(state, &row.user_id, &activity, importance, now).await?;
            time_to_go_payload(&activity, &said, now.timestamp())
        } else {
            state_payload(&activity, now.timestamp())
        };
        match push(state, &row.token, environment, urgent, payload).await {
            RelayOutcome::Delivered if activity.ended_at.is_some() => {
                devices::forget_activity(&state.db, &row.device_id, &row.id).await?;
            }
            RelayOutcome::Delivered => {
                sqlx::query!(
                    "UPDATE live_activities SET told_at = ? WHERE device_id = ? AND run_id = ?",
                    now_text,
                    row.device_id,
                    row.id
                )
                .execute(&state.db)
                .await?;
            }
            // The activity is gone from that phone.
            RelayOutcome::Unregistered | RelayOutcome::Refused(_) => {
                devices::forget_activity(&state.db, &row.device_id, &row.id).await?;
            }
            // Tried again at the next pass.
            RelayOutcome::Failed(code) => {
                tracing::debug!(code, "A phone could not be told how things stand");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::outbox::tests::{pair_phone, with_relay_v2};
    use crate::proactive::test_support::test_app;

    fn leave_by(until: DateTime<Utc>) -> New<'static> {
        New {
            kind: "leave_by",
            title: "Leave for the  dentist",
            detail: Some("12 min by car"),
            until: Some(until),
            card_id: Some("not-a-card"),
        }
    }

    #[tokio::test]
    async fn it_is_started_on_the_phone_updated_through_its_own_token_and_ended_when_its_moment_has_passed()
     {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        let now = Utc::now();
        let until = now + Duration::minutes(30);

        // No phone that can show it: said plainly, nothing kept.
        let refused = start(&app.state, &app.user_id, &leave_by(until), now)
            .await
            .unwrap();
        assert_eq!(refused.unwrap_err(), Refused::NoPhone);
        let give = |update: devices::DeviceUpdate| {
            devices::update(&app.state.db, &app.user_id, &device_id, update)
        };
        give(devices::DeviceUpdate {
            selu_activity_start_token: Some("start-1".into()),
            ..Default::default()
        })
        .await
        .unwrap();

        for (new, why) in [
            (
                New {
                    kind: "party",
                    ..leave_by(until)
                },
                Refused::Invalid,
            ),
            (
                New {
                    title: "  ",
                    ..leave_by(until)
                },
                Refused::Invalid,
            ),
            (
                New {
                    until: None,
                    ..leave_by(until)
                },
                Refused::NeedsAMoment,
            ),
            (
                New {
                    until: Some(now - Duration::minutes(1)),
                    ..leave_by(until)
                },
                Refused::NeedsAMoment,
            ),
        ] {
            assert_eq!(
                start(&app.state, &app.user_id, &new, now)
                    .await
                    .unwrap()
                    .unwrap_err(),
                why
            );
        }

        let (activity, shown) = start(&app.state, &app.user_id, &leave_by(until), now)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(shown, 1);
        // A card that is not this user's is not linked.
        assert_eq!(activity.card_id, None);
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 1);
        let body = &accepted[0].body;
        assert_eq!(body["device_token"], "start-1");
        assert_eq!(body["push_type"], "liveactivity");
        assert_eq!(body["priority"], 10);
        let aps = &body["payload"]["aps"];
        assert_eq!(aps["event"], "start");
        assert_eq!(aps["attributes-type"], "SeluActivityAttributes");
        assert_eq!(
            aps["attributes"],
            json!({ "activityId": activity.id, "kind": "leave_by", "cardId": null })
        );
        assert_eq!(
            aps["content-state"],
            json!({ "title": "Leave for the dentist", "detail": "12 min by car",
                    "until": until.timestamp() as f64, "endedAt": null })
        );
        assert_eq!(aps["alert"]["body"], "Leave for the dentist");

        // Changed before the phone handed over the activity's token: the
        // phone is told as soon as the token is there.
        let later = now + Duration::minutes(1);
        let changed = change(
            &app.state,
            &app.user_id,
            &activity.id,
            &Change {
                detail: Some("Traffic: 20 min by car"),
                ..Default::default()
            },
            later,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(changed.detail.as_deref(), Some("Traffic: 20 min by car"));
        assert_eq!(fake.accepted.lock().await.len(), 1);
        give(devices::DeviceUpdate {
            live_activity: Some(devices::LiveActivityToken {
                run_id: activity.id.clone(),
                token: Some("activity-1".into()),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
        upkeep(&app.state, later + Duration::seconds(30))
            .await
            .unwrap();
        // The sweep that ends what an older app shows for a run leaves it
        // alone.
        crate::notifications::activity::end_left_over(&app.state)
            .await
            .unwrap();
        crate::notifications::outbox::drain(&app.state).await;
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 2);
        assert_eq!(accepted[1].body["device_token"], "activity-1");
        assert_eq!(accepted[1].body["payload"]["aps"]["event"], "update");
        // Half an hour to go: this one may arrive when convenient.
        assert_eq!(accepted[1].body["priority"], 5);
        assert_eq!(
            accepted[1].body["payload"]["aps"]["content-state"]["detail"],
            "Traffic: 20 min by car"
        );
        // Nothing new: nothing sent.
        upkeep(&app.state, later + Duration::minutes(1))
            .await
            .unwrap();
        assert_eq!(fake.accepted.lock().await.len(), 2);

        // Its moment has come: told once more, so the phone can say "time to go".
        upkeep(&app.state, until + Duration::seconds(5))
            .await
            .unwrap();
        upkeep(&app.state, until + Duration::seconds(40))
            .await
            .unwrap();
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 3);
        assert_eq!(accepted[2].body["payload"]["aps"]["event"], "update");
        // "Time to go" cannot wait, and it lights the screen.
        assert_eq!(accepted[2].body["priority"], 10);
        let alert = &accepted[2].body["payload"]["aps"]["alert"];
        assert_eq!(alert["title"], "Time to go");
        assert_eq!(alert["body"], "Leave for the dentist");
        // The update before it carried none.
        assert!(accepted[1].body["payload"]["aps"]["alert"].is_null());

        // Its moment has passed: ended, the token forgotten.
        upkeep(&app.state, until + Duration::minutes(LINGER_MINUTES + 1))
            .await
            .unwrap();
        let accepted = fake.accepted.lock().await.clone();
        assert_eq!(accepted.len(), 4);
        assert_eq!(accepted[3].body["payload"]["aps"]["event"], "end");
        assert_eq!(accepted[3].body["priority"], 10);
        assert!(accepted[3].body["payload"]["aps"]["content-state"]["endedAt"].is_number());
        let tokens: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM live_activities")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(tokens, 0);
        let again = change(
            &app.state,
            &app.user_id,
            &activity.id,
            &Change {
                end: true,
                ..Default::default()
            },
            now,
        )
        .await
        .unwrap();
        assert_eq!(again.unwrap_err(), Refused::NotFound);
    }

    #[test]
    fn time_to_go_sounds_unless_the_user_is_not_to_be_disturbed() {
        // (quiet hours, a Focus, the card gets through) → a sound.
        assert!(aloud(false, false, false));
        assert!(!aloud(true, false, false));
        assert!(!aloud(false, true, false));
        assert!(aloud(true, true, true));

        let now = Utc::now();
        let activity = Activity {
            id: "a".into(),
            kind: "leave_by".into(),
            title: "Leave for the dentist".into(),
            detail: None,
            until: Some(now),
            card_id: None,
            ended_at: None,
            created_at: now,
        };
        let said = |aloud| TimeToGo {
            title: "Zeit zu gehen".into(),
            body: activity.title.clone(),
            aloud,
        };
        let loud = time_to_go_payload(&activity, &said(true), 5);
        assert_eq!(loud["aps"]["event"], "update");
        assert_eq!(
            loud["aps"]["alert"],
            json!({ "title": "Zeit zu gehen", "body": "Leave for the dentist", "sound": "default" })
        );
        assert!(loud["aps"]["content-state"]["until"].is_number());
        let quiet = time_to_go_payload(&activity, &said(false), 5);
        assert_eq!(
            quiet["aps"]["alert"],
            json!({ "title": "Zeit zu gehen", "body": "Leave for the dentist" })
        );
    }

    /// Start a countdown on a paired phone that has handed over the
    /// activity's token, with a card behind it of the given importance.
    async fn counting_down(
        app: &crate::proactive::test_support::TestApp,
        device_id: &str,
        importance: i64,
        now: DateTime<Utc>,
    ) -> Activity {
        let give = |update: devices::DeviceUpdate| {
            devices::update(&app.state.db, &app.user_id, device_id, update)
        };
        give(devices::DeviceUpdate {
            selu_activity_start_token: Some("start-1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        sqlx::query(
            "INSERT OR REPLACE INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance,
                                urgency, decision, status, signal_ids)
             VALUES ('card-1', ?, 'heads_up', 'T', '', '', 't', ?, 'today', 'notify', 'new', '[]')",
        )
        .bind(&app.user_id)
        .bind(importance)
        .execute(&app.state.db)
        .await
        .unwrap();
        let new = New {
            card_id: Some("card-1"),
            ..leave_by(now + Duration::minutes(30))
        };
        let (activity, _) = start(&app.state, &app.user_id, &new, now)
            .await
            .unwrap()
            .unwrap();
        give(devices::DeviceUpdate {
            live_activity: Some(devices::LiveActivityToken {
                run_id: activity.id.clone(),
                token: Some("activity-1".into()),
            }),
            ..Default::default()
        })
        .await
        .unwrap();
        activity
    }

    #[tokio::test]
    async fn time_to_go_is_in_the_users_language_and_silent_in_quiet_hours_unless_the_card_gets_through()
     {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        let db = &app.state.db;
        sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
            .bind(&app.user_id)
            .execute(db)
            .await
            .unwrap();
        let now = Utc::now();
        // The middle of the night where the user is.
        crate::proactive::test_support::set_local_hour(&app, 2).await;

        let last_alert = || async {
            let accepted = fake.accepted.lock().await;
            let body = &accepted.last().unwrap().body;
            assert_eq!(body["priority"], 10);
            assert_eq!(body["payload"]["aps"]["event"], "update");
            body["payload"]["aps"]["alert"].clone()
        };

        // An ordinary card behind it: shown, no sound.
        let activity = counting_down(&app, &device_id, 70, now).await;
        let moment = now + Duration::minutes(30) + Duration::seconds(5);
        upkeep(&app.state, moment).await.unwrap();
        assert_eq!(
            last_alert().await,
            json!({ "title": "Zeit zu gehen", "body": "Leave for the dentist" })
        );
        let end = Change {
            end: true,
            ..Default::default()
        };
        change(&app.state, &app.user_id, &activity.id, &end, moment)
            .await
            .unwrap()
            .unwrap();

        // A card that gets through quiet hours: with a sound.
        counting_down(&app, &device_id, 95, now).await;
        upkeep(&app.state, moment).await.unwrap();
        assert_eq!(last_alert().await["sound"], "default");
    }

    #[tokio::test]
    async fn a_phone_that_hears_of_the_moment_late_is_shown_it_without_an_alert() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        let now = Utc::now();
        let activity = counting_down(&app, &device_id, 70, now).await;
        // The phone lost the activity's token over the moment to leave.
        sqlx::query("DELETE FROM live_activities")
            .execute(&app.state.db)
            .await
            .unwrap();
        let moment = now + Duration::minutes(30);
        upkeep(&app.state, moment + Duration::seconds(5))
            .await
            .unwrap();
        devices::update(
            &app.state.db,
            &app.user_id,
            &device_id,
            devices::DeviceUpdate {
                live_activity: Some(devices::LiveActivityToken {
                    run_id: activity.id.clone(),
                    token: Some("activity-2".into()),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        upkeep(
            &app.state,
            moment + Duration::minutes(SAID_WITHIN_MINUTES + 1),
        )
        .await
        .unwrap();
        let accepted = fake.accepted.lock().await;
        let body = &accepted.last().unwrap().body;
        assert_eq!(body["device_token"], "activity-2");
        assert_eq!(body["payload"]["aps"]["event"], "update");
        assert_eq!(body["priority"], 10);
        assert!(body["payload"]["aps"]["alert"].is_null());
    }

    #[test]
    fn an_update_cannot_wait_when_the_moment_is_close_or_the_card_matters_now() {
        let now = Utc::now();
        let activity = |until: Option<DateTime<Utc>>| Activity {
            id: "a".into(),
            kind: "leave_by".into(),
            title: "Leave".into(),
            detail: None,
            until,
            card_id: None,
            ended_at: None,
            created_at: now,
        };
        let minutes = |minutes| Some(now + Duration::minutes(minutes));
        // Nothing to count down to, or a moment far off: when convenient.
        assert!(!cannot_wait(&activity(None), None, now));
        assert!(!cannot_wait(
            &activity(minutes(CLOSE_MINUTES + 1)),
            None,
            now
        ));
        assert!(!cannot_wait(&activity(minutes(90)), Some("today"), now));
        assert!(!cannot_wait(&activity(None), Some("whenever"), now));
        // Close, or already here.
        assert!(cannot_wait(&activity(minutes(CLOSE_MINUTES)), None, now));
        assert!(cannot_wait(&activity(minutes(-1)), None, now));
        // About a card that matters right now, however far off.
        assert!(cannot_wait(&activity(minutes(90)), Some("now"), now));
        assert!(cannot_wait(&activity(None), Some("now"), now));
    }

    #[tokio::test]
    async fn an_update_is_sent_when_convenient_unless_it_cannot_wait() {
        let mut app = test_app().await;
        let fake = with_relay_v2(&mut app).await;
        let device_id = pair_phone(&app, "push-token-1").await;
        let give = |update: devices::DeviceUpdate| {
            devices::update(&app.state.db, &app.user_id, &device_id, update)
        };
        give(devices::DeviceUpdate {
            selu_activity_start_token: Some("start-1".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO cards (id, user_id, kind, title, body_md, why, topic_key, importance, urgency,
                                decision, status, signal_ids)
             VALUES ('card-1', ?, 'heads_up', 'T', '', '', 't', 70, 'today', 'notify', 'new', '[]')",
        )
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();

        let now = Utc::now();
        let (watching, _) = start(
            &app.state,
            &app.user_id,
            &New {
                kind: "watching",
                title: "Parcel on its way",
                detail: None,
                until: None,
                card_id: Some("card-1"),
            },
            now,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(watching.card_id.as_deref(), Some("card-1"));
        let (leaving, _) = start(
            &app.state,
            &app.user_id,
            &New {
                card_id: None,
                ..leave_by(now + Duration::hours(2))
            },
            now,
        )
        .await
        .unwrap()
        .unwrap();
        for (activity, token) in [(&watching, "aa01"), (&leaving, "aa02")] {
            give(devices::DeviceUpdate {
                live_activity: Some(devices::LiveActivityToken {
                    run_id: activity.id.clone(),
                    token: Some(token.into()),
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        }

        // What the last push said, and how it was sent.
        let last = || async {
            let accepted = fake.accepted.lock().await;
            let body = &accepted.last().unwrap().body;
            (
                accepted.len(),
                body["device_token"].as_str().unwrap().to_string(),
                body["payload"]["aps"]["event"]
                    .as_str()
                    .unwrap()
                    .to_string(),
                body["priority"].as_u64().unwrap(),
            )
        };
        let says = |activity: &Activity, detail: &'static str, at: DateTime<Utc>| {
            let id = activity.id.clone();
            let (state, user_id) = (&app.state, &app.user_id);
            async move {
                let change = Change {
                    detail: Some(detail),
                    ..Default::default()
                };
                super::change(state, user_id, &id, &change, at)
                    .await
                    .unwrap()
                    .unwrap();
            }
        };
        let at = |seconds| now + Duration::seconds(seconds);

        // Both starts went out as "now".
        assert_eq!(last().await.0, 2);
        assert!(
            fake.accepted
                .lock()
                .await
                .iter()
                .all(|push| push.body["priority"] == 10)
        );

        // Nothing to count down to, a card for today: when convenient.
        says(&watching, "Out for delivery", at(10)).await;
        assert_eq!(last().await, (3, "aa01".into(), "update".into(), 5));
        // Two hours to go: when convenient.
        says(&leaving, "14 min by car", at(20)).await;
        assert_eq!(last().await, (4, "aa02".into(), "update".into(), 5));

        // The card now matters right now: at once.
        sqlx::query("UPDATE cards SET urgency = 'now' WHERE id = 'card-1'")
            .execute(&app.state.db)
            .await
            .unwrap();
        says(&watching, "Two stops away", at(30)).await;
        assert_eq!(last().await, (5, "aa01".into(), "update".into(), 10));

        // The moment moved close: at once.
        super::change(
            &app.state,
            &app.user_id,
            &leaving.id,
            &Change {
                until: Some(at(40) + Duration::minutes(10)),
                ..Default::default()
            },
            at(40),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(last().await, (6, "aa02".into(), "update".into(), 10));

        // The end is always sent at once, also of what could wait before.
        sqlx::query("UPDATE cards SET urgency = 'whenever' WHERE id = 'card-1'")
            .execute(&app.state.db)
            .await
            .unwrap();
        super::change(
            &app.state,
            &app.user_id,
            &watching.id,
            &Change {
                end: true,
                ..Default::default()
            },
            at(50),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(last().await, (7, "aa01".into(), "end".into(), 10));
    }
}
