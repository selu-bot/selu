//! Notify now, hold, ask, or drop.
//!
//! The model proposes; a deterministic policy disposes. Nothing a model says
//! can get past quiet hours. There is no count of how much may be said in a
//! day: how much the Selu says depends on what is going on, judged by the
//! engine and by how readily this Selu speaks up.

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveTime, Timelike, Utc};
use chrono_tz::Tz;
use sqlx::SqlitePool;

use crate::persona::Persona;
use crate::proactive::cards::Proposal;
use crate::services::timestamps::to_rfc3339_utc;

/// What one step of `proactivity` means in numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProactivityLevel {
    pub proactivity: &'static str,
    /// From this importance an urgent card notifies.
    pub notify_from: i64,
    /// From this importance an urgent card notifies even in quiet hours.
    pub critical_from: i64,
    /// Something for today is shown on the phone without a sound instead of
    /// waiting for the next briefing.
    pub today_notifies_passively: bool,
}

/// The one table of the delivery policy's numbers, so they can be tuned in
/// one place. `proactivity` is the user's only knob: it picks a row.
pub const PROACTIVITY_LEVELS: [ProactivityLevel; 3] = [
    ProactivityLevel {
        proactivity: "quiet",
        notify_from: 80,
        critical_from: 95,
        today_notifies_passively: false,
    },
    ProactivityLevel {
        proactivity: "balanced",
        notify_from: 65,
        critical_from: 90,
        today_notifies_passively: true,
    },
    ProactivityLevel {
        proactivity: "eager",
        notify_from: 50,
        critical_from: 85,
        today_notifies_passively: true,
    },
];
/// The row used when a stored value is not one of the three.
const DEFAULT_LEVEL: usize = 1;

/// Below this importance no card is made at all, whatever the level.
pub const DROP_BELOW: i64 = 20;
/// The same topic is not announced again within this many hours.
pub const TOPIC_DEDUP_HOURS: i64 = 24;

/// The delivery policy of one user: the numbers of their `proactivity` level
/// and their quiet hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    /// Below this importance no card is made at all.
    pub drop_below: i64,
    /// From this importance an urgent card notifies.
    pub notify_from: i64,
    /// From this importance an urgent card notifies even in quiet hours.
    pub critical_from: i64,
    /// Something for today is shown without a sound instead of waiting.
    pub today_notifies_passively: bool,
    /// Quiet hours in the user's local time, as minutes of the day:
    /// `[start, end)`, across midnight when the start is later than the end.
    /// The same start and end means there are no quiet hours.
    pub quiet_start_minute: u32,
    pub quiet_end_minute: u32,
    /// The same topic is not announced again within this many hours.
    pub topic_dedup_hours: i64,
}

fn minute_of_day(time: NaiveTime) -> u32 {
    time.hour() * 60 + time.minute()
}

impl Policy {
    /// The policy a persona asks for.
    pub fn for_persona(persona: &Persona) -> Self {
        let level = PROACTIVITY_LEVELS
            .iter()
            .find(|level| level.proactivity == persona.proactivity)
            .unwrap_or(&PROACTIVITY_LEVELS[DEFAULT_LEVEL]);
        Self {
            drop_below: DROP_BELOW,
            notify_from: level.notify_from,
            critical_from: level.critical_from,
            today_notifies_passively: level.today_notifies_passively,
            quiet_start_minute: minute_of_day(persona.quiet_start()),
            quiet_end_minute: minute_of_day(persona.quiet_end()),
            topic_dedup_hours: TOPIC_DEDUP_HOURS,
        }
    }

    /// The policy of the user as they are set up right now.
    pub async fn for_user(db: &SqlitePool, user_id: &str) -> Self {
        Self::for_persona(&crate::persona::load_or_default(db, user_id).await)
    }

    pub fn in_quiet_hours(&self, local_minute: u32) -> bool {
        let (start, end) = (self.quiet_start_minute, self.quiet_end_minute);
        if start == end {
            false
        } else if start > end {
            local_minute >= start || local_minute < end
        } else {
            local_minute >= start && local_minute < end
        }
    }
}

/// What the policy needs to know about the moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryState {
    /// The minute of the day where the user is (0..1440).
    pub local_minute: u32,
    /// A card about the same topic from the last 24 hours, if there is one.
    pub same_topic_card: Option<String>,
    /// One of the user's devices says they do not want to be disturbed
    /// right now. Only ever known when a device reports it.
    pub focus_on: bool,
    /// Where sound would come out on the device that said so last
    /// (`headphones`, `car`, `speaker` …), if one did lately. Known to the
    /// policy; no decision depends on it yet.
    pub audio_route: Option<String>,
    /// The run composes a briefing at one of the day's digest moments.
    pub digest_run: bool,
    /// The user asked for exactly this at exactly this time (a reminder).
    /// Set by core from where the wake-up came from, never by a model.
    pub user_request: bool,
    /// The card is about something a rule the user stated asks to be told
    /// about. Set by core from the rule that passed the signal on, never by
    /// a model.
    pub stated: Option<Stated>,
    /// The card is about something a person asked the user in particular
    /// for, in a message to them alone or one addressed to them in a group.
    /// Set by core from why the signal was passed on, never by a model.
    pub asked_directly: bool,
}

/// What the user's rule says about how to tell.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stated {
    /// Each time gets its own notification: nothing is merged.
    pub each_time: bool,
    /// Tell at once in quiet hours and while a Focus is on as well.
    pub even_in_quiet_hours: bool,
}

/// Why a card the user asked for was kept for the morning.
pub const STATED_HELD: &str =
    "held: quiet hours; you asked to be told, so you hear of it in the morning";

/// Why a card about something a person asked for was kept for the morning.
pub const ASKED_HELD: &str =
    "held: quiet hours; someone asks you for something, so you hear of it in the morning";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Notify,
    Digest,
    Silent,
    Ask,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Notify => "notify",
            Self::Digest => "digest",
            Self::Silent => "silent",
            Self::Ask => "ask",
        }
    }

    /// Whether the user is reached out to, beyond the card showing up.
    pub fn interrupts(self) -> bool {
        matches!(self, Self::Notify | Self::Ask)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Not worth a card.
    Drop { note: &'static str },
    /// The same thing was already said: update that card, notify nobody.
    Merge { card_id: String },
    Card {
        decision: Decision,
        note: Option<&'static str>,
        /// Shown on the phone without sound or lighting up the screen. With
        /// `Decision::Silent` (a report of what was done) that is all that
        /// happens beyond the card; without it such a card reaches no phone.
        passive: bool,
    },
}

/// The delivery policy. Pure: the same proposal at the same moment always
/// gets the same answer.
pub fn route(proposal: &Proposal, state: &DeliveryState, policy: &Policy) -> Route {
    let card = |decision, note| Route::Card {
        decision,
        note,
        passive: false,
    };
    let quietly = |note| Route::Card {
        decision: Decision::Notify,
        note: Some(note),
        passive: true,
    };
    // What the user asked for at a time they chose is delivered then,
    // whatever the hour: they set that time.
    if state.user_request {
        return card(Decision::Notify, None);
    }
    let quiet_hours = policy.in_quiet_hours(state.local_minute);
    // What a rule of the user asks to be told about is told: how important
    // or urgent a model finds it does not come into it. Only the hour does,
    // unless the rule says "even at night". Something the Selu needs an
    // answer to, or did, keeps its own way below.
    if let (Some(stated), false) = (
        state.stated,
        matches!(proposal.kind.as_str(), "approval" | "question" | "done"),
    ) {
        if let (false, Some(card_id)) = (stated.each_time, &state.same_topic_card) {
            return Route::Merge {
                card_id: card_id.clone(),
            };
        }
        let critical = stated.even_in_quiet_hours
            || (proposal.urgency == "now" && proposal.importance >= policy.critical_from);
        return if quiet_hours && !critical {
            card(Decision::Digest, Some(STATED_HELD))
        } else if state.focus_on && !critical {
            quietly("delivered without a sound: you asked not to be disturbed")
        } else {
            card(Decision::Notify, None)
        };
    }
    // Someone asked the user in particular for something: they hear of it the
    // day it arrives, once and without a sound, whatever number a model
    // put on it and whether what is asked is due today, later or never.
    // It rings only where anything rings — urgent and important enough,
    // decided below — and at night it waits for the morning. A Selu set
    // to quiet keeps it for the briefing like everything else.
    if state.asked_directly
        && policy.today_notifies_passively
        && !matches!(
            proposal.kind.as_str(),
            "approval" | "question" | "done" | "briefing"
        )
        && !(proposal.urgency == "now" && proposal.importance >= policy.notify_from)
    {
        if let Some(card_id) = &state.same_topic_card {
            return Route::Merge {
                card_id: card_id.clone(),
            };
        }
        return if quiet_hours {
            card(Decision::Digest, Some(ASKED_HELD))
        } else {
            quietly("delivered without a sound: someone asks you for something")
        };
    }
    if proposal.importance < policy.drop_below {
        return Route::Drop {
            note: "not important enough to mention",
        };
    }
    if let Some(card_id) = &state.same_topic_card {
        return Route::Merge {
            card_id: card_id.clone(),
        };
    }
    match proposal.kind.as_str() {
        // Something the Selu needs from the user is always delivered.
        "approval" | "question" => return card(Decision::Ask, None),
        // An action already taken is shown, not announced: the card is
        // `silent`, never sounds and never lights a screen. In the daytime a phone lists it without a sound,
        // with the way to take it back; in quiet hours it only waits in
        // the chat.
        "done" => {
            return Route::Card {
                decision: Decision::Silent,
                note: None,
                passive: !quiet_hours,
            };
        }
        // A briefing is the digest: it goes out at its moment. Only a
        // digest run can make one; anywhere else it is an ordinary card.
        "briefing" if state.digest_run => {
            return if quiet_hours {
                quietly("delivered without a sound: quiet hours")
            } else if state.focus_on {
                quietly("delivered without a sound: you asked not to be disturbed")
            } else {
                card(Decision::Notify, None)
            };
        }
        _ => {}
    }
    if proposal.urgency == "today"
        && policy.today_notifies_passively
        && proposal.importance >= policy.notify_from
        && !quiet_hours
    {
        return quietly("delivered without a sound: it is for today, not for this minute");
    }
    if proposal.urgency != "now" {
        return card(
            Decision::Digest,
            Some("held: it can wait for the next briefing"),
        );
    }
    if proposal.importance < policy.notify_from {
        return card(
            Decision::Digest,
            Some("held: not important enough to interrupt"),
        );
    }
    let critical = proposal.importance >= policy.critical_from;
    if quiet_hours && !critical {
        return card(Decision::Digest, Some("held: quiet hours"));
    }
    if state.focus_on && !critical {
        return quietly("delivered without a sound: you asked not to be disturbed");
    }
    card(Decision::Notify, None)
}

/// The note on a card a stated rule asked for that was kept overnight and
/// told when quiet hours were over, because no summary carried it.
pub const STATED_TOLD_AFTER_QUIET: &str =
    "told now that quiet hours are over: you asked to be told, and no summary carried it";

/// How long a device's "do not disturb" is believed without hearing from it
/// again.
pub const FOCUS_BELIEVED_HOURS: i64 = 12;
/// Where sound comes out changes quickly: what a device said is believed
/// for this long.
pub const AUDIO_ROUTE_BELIEVED_MINUTES: i64 = 30;

/// Read the moment the policy decides in.
pub async fn load_state(
    db: &SqlitePool,
    user_id: &str,
    topic_key: &str,
    tz: Tz,
    now: DateTime<Utc>,
    policy: &Policy,
) -> Result<DeliveryState> {
    let topic_since = to_rfc3339_utc(now - Duration::hours(policy.topic_dedup_hours));
    let same_topic_card: Option<String> = sqlx::query_scalar!(
        r#"SELECT id as "id!" FROM cards
           WHERE user_id = ? AND topic_key = ? AND created_at >= ? AND status <> 'expired'
           ORDER BY created_at DESC LIMIT 1"#,
        user_id,
        topic_key,
        topic_since
    )
    .fetch_optional(db)
    .await?;
    let focus_since = to_rfc3339_utc(now - Duration::hours(FOCUS_BELIEVED_HOURS));
    let focus_on = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "on!: i64" FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND focus_at >= ?
             AND json_extract(focus_json, '$.active') = 1
             AND COALESCE(json_extract(focus_json, '$.level'), '') <> 'normal'"#,
        user_id,
        focus_since
    )
    .fetch_one(db)
    .await?
        > 0;
    let route_since = to_rfc3339_utc(now - Duration::minutes(AUDIO_ROUTE_BELIEVED_MINUTES));
    let audio_route: Option<String> = sqlx::query_scalar!(
        r#"SELECT audio_route as "audio_route!" FROM devices
           WHERE user_id = ? AND revoked_at IS NULL AND audio_route IS NOT NULL AND audio_route_at >= ?
           ORDER BY audio_route_at DESC LIMIT 1"#,
        user_id,
        route_since
    )
    .fetch_optional(db)
    .await?;
    Ok(DeliveryState {
        local_minute: minute_of_day(now.with_timezone(&tz).time()),
        same_topic_card,
        focus_on,
        audio_route,
        digest_run: false,
        user_request: false,
        stated: None,
        asked_directly: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal(kind: &str, importance: i64, urgency: &str) -> Proposal {
        Proposal {
            kind: kind.into(),
            title: "t".into(),
            body_md: "b".into(),
            why: "w".into(),
            topic_key: "k".into(),
            importance,
            urgency: urgency.into(),
            actions: Vec::new(),
        }
    }

    fn at(hour: u32) -> DeliveryState {
        DeliveryState {
            local_minute: hour * 60,
            ..DeliveryState::default()
        }
    }

    fn balanced() -> Policy {
        Policy::for_persona(&Persona::default())
    }

    fn with(proactivity: &str, quiet_start: &str, quiet_end: &str) -> Policy {
        Policy::for_persona(&Persona {
            proactivity: proactivity.into(),
            quiet_start_local: quiet_start.into(),
            quiet_end_local: quiet_end.into(),
            ..Persona::default()
        })
    }

    fn at_time(hour: u32, minute: u32) -> DeliveryState {
        DeliveryState {
            local_minute: hour * 60 + minute,
            ..DeliveryState::default()
        }
    }

    fn decision(route: Route) -> (Decision, Option<&'static str>) {
        match route {
            Route::Card { decision, note, .. } => (decision, note),
            other => panic!("expected a card, got {other:?}"),
        }
    }

    fn passive(route: Route) -> bool {
        matches!(
            route,
            Route::Card {
                passive: true,
                decision: Decision::Notify,
                ..
            }
        )
    }

    #[test]
    fn what_is_for_today_is_shown_without_a_sound_unless_the_selu_is_quiet() {
        for (proactivity, from) in [("balanced", 65), ("eager", 50)] {
            let policy = with(proactivity, "22:00", "07:00");
            let today = proposal("heads_up", from, "today");
            assert!(passive(route(&today, &at(14), &policy)), "{proactivity}");
            // Not at night, not when it matters little, not for "whenever".
            assert_eq!(decision(route(&today, &at(3), &policy)).0, Decision::Digest);
            assert_eq!(
                decision(route(
                    &proposal("heads_up", from - 1, "today"),
                    &at(14),
                    &policy
                ))
                .0,
                Decision::Digest
            );
            assert_eq!(
                decision(route(
                    &proposal("heads_up", 99, "whenever"),
                    &at(14),
                    &policy
                ))
                .0,
                Decision::Digest
            );
            // It rings only where it rang before: for "now".
            let now = route(&proposal("heads_up", from, "now"), &at(14), &policy);
            assert_eq!(decision(now.clone()).0, Decision::Notify);
            assert!(!passive(now));
        }
        // A quiet Selu holds it for the briefing.
        assert_eq!(
            decision(route(
                &proposal("heads_up", 99, "today"),
                &at(14),
                &with("quiet", "22:00", "07:00")
            ))
            .0,
            Decision::Digest
        );
    }

    #[test]
    fn what_someone_asks_for_directly_is_told_the_same_day_without_a_sound() {
        let asked = |hour| DeliveryState {
            asked_directly: true,
            ..at(hour)
        };
        let quietly = |route: Route| {
            passive(route.clone())
                && decision(route).1
                    == Some("delivered without a sound: someone asks you for something")
        };
        for proactivity in ["balanced", "eager"] {
            let policy = with(proactivity, "22:00", "07:00");
            // Whatever number and urgency the look put on it: due on a
            // later day, no date at all, rated low.
            for (importance, urgency) in [
                (55, "today"),
                (40, "whenever"),
                (5, "today"),
                (policy.notify_from - 1, "now"),
            ] {
                assert!(
                    quietly(route(
                        &proposal("heads_up", importance, urgency),
                        &asked(14),
                        &policy
                    )),
                    "{proactivity} {importance} {urgency}"
                );
            }
            // At night it waits for the morning, and says why.
            assert_eq!(
                decision(route(
                    &proposal("heads_up", 55, "today"),
                    &asked(3),
                    &policy
                )),
                (Decision::Digest, Some(ASKED_HELD))
            );
            // It rings where anything rings, by the rules that were there.
            let urgent = route(&proposal("heads_up", 80, "now"), &asked(14), &policy);
            assert_eq!(decision(urgent.clone()), (Decision::Notify, None));
            assert!(!passive(urgent));
            assert_eq!(
                decision(route(&proposal("heads_up", 80, "now"), &asked(3), &policy)).0,
                Decision::Digest
            );
        }
        // Told once: more about the same thing joins the card that is there.
        let again = DeliveryState {
            same_topic_card: Some("card-1".into()),
            ..asked(14)
        };
        assert_eq!(
            route(&proposal("heads_up", 55, "today"), &again, &balanced()),
            Route::Merge {
                card_id: "card-1".into()
            }
        );
        // A quiet Selu keeps it for the briefing, like everything else.
        assert_eq!(
            decision(route(
                &proposal("heads_up", 55, "today"),
                &asked(14),
                &with("quiet", "22:00", "07:00")
            ))
            .0,
            Decision::Digest
        );
        // What the Selu needs an answer to keeps its own way.
        assert_eq!(
            decision(route(
                &proposal("question", 55, "today"),
                &asked(14),
                &balanced()
            ))
            .0,
            Decision::Ask
        );
    }

    #[test]
    fn while_the_user_does_not_want_to_be_disturbed_cards_arrive_without_a_sound() {
        let focused = DeliveryState {
            focus_on: true,
            ..at(14)
        };
        let urgent = route(&proposal("heads_up", 80, "now"), &focused, &balanced());
        assert!(passive(urgent.clone()));
        assert_eq!(
            decision(urgent).1,
            Some("delivered without a sound: you asked not to be disturbed")
        );
        // What is critical still comes through aloud; a question still asks.
        let critical = route(&proposal("heads_up", 95, "now"), &focused, &balanced());
        assert!(!passive(critical.clone()));
        assert_eq!(decision(critical).0, Decision::Notify);
        assert_eq!(
            decision(route(
                &proposal("question", 50, "now"),
                &focused,
                &balanced()
            ))
            .0,
            Decision::Ask
        );
        // Focus never turns a held card into a notification.
        assert_eq!(
            decision(route(
                &proposal("heads_up", 50, "now"),
                &focused,
                &balanced()
            ))
            .0,
            Decision::Digest
        );
    }

    #[test]
    fn a_briefing_goes_out_at_its_moment_and_only_a_digest_run_can_make_one() {
        let digest = |hour| DeliveryState {
            digest_run: true,
            ..at(hour)
        };
        // Whatever importance the model gave it.
        let briefing = proposal("briefing", 30, "whenever");
        assert_eq!(
            route(&briefing, &digest(8), &balanced()),
            Route::Card {
                decision: Decision::Notify,
                note: None,
                passive: false
            }
        );
        // A day that starts inside quiet hours: shown, but without a sound.
        assert!(passive(route(&briefing, &digest(5), &balanced())));
        let focused = DeliveryState {
            focus_on: true,
            ..digest(8)
        };
        assert!(passive(route(&briefing, &focused, &balanced())));
        // Outside a digest run, calling a card a briefing gets it nowhere.
        assert_eq!(
            decision(route(&briefing, &at(8), &balanced())).0,
            Decision::Digest
        );
        // Not worth mentioning is not worth a briefing either.
        assert!(matches!(
            route(&proposal("briefing", 5, "today"), &digest(8), &balanced()),
            Route::Drop { .. }
        ));
    }

    #[test]
    fn what_the_user_asked_for_at_a_time_they_chose_arrives_then() {
        // In the middle of the night, with a quiet Selu, in a Focus, with a
        // low importance and the same topic told before: it still arrives.
        let state = DeliveryState {
            user_request: true,
            focus_on: true,
            same_topic_card: Some("card-1".into()),
            ..at(3)
        };
        assert_eq!(
            route(
                &proposal("heads_up", 5, "whenever"),
                &state,
                &with("quiet", "22:00", "07:00")
            ),
            Route::Card {
                decision: Decision::Notify,
                note: None,
                passive: false
            }
        );
    }

    #[test]
    fn urgent_and_important_notifies_in_the_daytime() {
        assert_eq!(
            decision(route(
                &proposal("heads_up", 80, "now"),
                &at(14),
                &balanced()
            )),
            (Decision::Notify, None)
        );
    }

    #[test]
    fn a_card_proposed_inside_quiet_hours_is_held() {
        for hour in [22, 23, 0, 3, 6] {
            assert_eq!(
                decision(route(
                    &proposal("heads_up", 80, "now"),
                    &at(hour),
                    &balanced()
                )),
                (Decision::Digest, Some("held: quiet hours")),
                "hour {hour}"
            );
        }
        for hour in [7, 12, 21] {
            assert_eq!(
                decision(route(
                    &proposal("heads_up", 80, "now"),
                    &at(hour),
                    &balanced()
                ))
                .0,
                Decision::Notify,
                "hour {hour}"
            );
        }
        // Only what is critical gets through the night.
        assert_eq!(
            decision(route(&proposal("heads_up", 95, "now"), &at(3), &balanced())).0,
            Decision::Notify
        );
    }

    /// Decision 45: no count of notifications. However many cards notified
    /// already, the next one that is urgent and important still does — the
    /// policy does not even know the number.
    #[test]
    fn there_is_no_cap_on_how_often_the_selu_speaks_up() {
        for _ in 0..200 {
            assert_eq!(
                decision(route(
                    &proposal("heads_up", 80, "now"),
                    &at(14),
                    &balanced()
                )),
                (Decision::Notify, None)
            );
        }
    }

    #[test]
    fn what_can_wait_or_matters_little_is_held_or_dropped() {
        // For today and below what a balanced Selu speaks up for.
        assert_eq!(
            decision(route(
                &proposal("heads_up", 64, "today"),
                &at(14),
                &balanced()
            ))
            .0,
            Decision::Digest
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 95, "whenever"),
                &at(14),
                &balanced()
            ))
            .0,
            Decision::Digest
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 50, "now"),
                &at(14),
                &balanced()
            )),
            (
                Decision::Digest,
                Some("held: not important enough to interrupt")
            )
        );
        assert_eq!(
            route(&proposal("heads_up", 10, "now"), &at(14), &balanced()),
            Route::Drop {
                note: "not important enough to mention"
            }
        );
    }

    #[test]
    fn the_same_topic_within_a_day_merges_instead_of_repeating() {
        let mut state = at(14);
        state.same_topic_card = Some("card-1".into());
        assert_eq!(
            route(&proposal("heads_up", 99, "now"), &state, &balanced()),
            Route::Merge {
                card_id: "card-1".into()
            }
        );
    }

    /// The plan's two sentences about a finished action, both kept: it is
    /// `silent` ("shown, not announced"), and its notification is the
    /// quietest there is ("passive for done reports").
    #[test]
    fn what_was_done_is_listed_on_the_phone_without_a_sound_and_not_at_night() {
        let quietly = |hour: u32, state: DeliveryState, policy: &Policy| match route(
            &proposal("done", 99, "now"),
            &DeliveryState {
                local_minute: hour * 60,
                ..state
            },
            policy,
        ) {
            Route::Card {
                decision: Decision::Silent,
                note: None,
                passive,
            } => passive,
            other => panic!("a finished action is always a silent card, got {other:?}"),
        };
        // However important and urgent the run called it, and however
        // readily this Selu speaks up: never more than without a sound.
        for proactivity in ["quiet", "balanced", "eager"] {
            let policy = with(proactivity, "22:00", "07:00");
            assert!(quietly(14, DeliveryState::default(), &policy));
            // In quiet hours not even that: the card waits in the chat.
            assert!(!quietly(3, DeliveryState::default(), &policy));
            assert!(!quietly(22, DeliveryState::default(), &policy));
        }
        // A phone that does not want to be disturbed holds back what
        // arrives without a sound by itself.
        let focused = DeliveryState {
            focus_on: true,
            ..DeliveryState::default()
        };
        assert!(quietly(14, focused, &balanced()));
        // Too unimportant to mention, or said already: no card, no word.
        assert!(matches!(
            route(&proposal("done", 10, "now"), &at(14), &balanced()),
            Route::Drop { .. }
        ));
        let said = DeliveryState {
            same_topic_card: Some("card-1".into()),
            ..at(14)
        };
        assert!(matches!(
            route(&proposal("done", 99, "now"), &said, &balanced()),
            Route::Merge { .. }
        ));
    }

    #[test]
    fn questions_always_ask_and_finished_actions_stay_silent() {
        let night = at(3);
        assert_eq!(
            decision(route(
                &proposal("question", 30, "whenever"),
                &night,
                &balanced()
            ))
            .0,
            Decision::Ask
        );
        assert_eq!(
            decision(route(
                &proposal("approval", 30, "today"),
                &night,
                &balanced()
            ))
            .0,
            Decision::Ask
        );
        assert_eq!(
            decision(route(&proposal("done", 99, "now"), &at(14), &balanced())).0,
            Decision::Silent
        );
    }

    #[test]
    fn each_proactivity_level_has_its_own_thresholds() {
        // The plan's table: notify threshold and critical threshold.
        for (proactivity, notify_from, critical_from) in
            [("quiet", 80, 95), ("balanced", 65, 90), ("eager", 50, 85)]
        {
            let policy = with(proactivity, "22:00", "07:00");
            assert_eq!(
                (policy.notify_from, policy.critical_from),
                (notify_from, critical_from),
                "{proactivity}"
            );
            // The rest is the same for everybody.
            assert_eq!((policy.drop_below, policy.topic_dedup_hours), (20, 24));

            let urgent = |importance| proposal("heads_up", importance, "now");
            // Just under the notify threshold it is held, at the threshold it notifies.
            assert_eq!(
                decision(route(&urgent(notify_from - 1), &at(14), &policy)),
                (
                    Decision::Digest,
                    Some("held: not important enough to interrupt")
                ),
                "{proactivity}"
            );
            assert_eq!(
                decision(route(&urgent(notify_from), &at(14), &policy)).0,
                Decision::Notify,
                "{proactivity}"
            );
            // Only the critical gets through the night.
            assert_eq!(
                decision(route(&urgent(critical_from - 1), &at(3), &policy)),
                (Decision::Digest, Some("held: quiet hours")),
                "{proactivity}"
            );
            assert_eq!(
                decision(route(&urgent(critical_from), &at(3), &policy)).0,
                Decision::Notify,
                "{proactivity}"
            );
        }
        // The same card is told by an eager Selu and held by a quiet one.
        let card = proposal("heads_up", 60, "now");
        assert_eq!(
            decision(route(&card, &at(14), &with("eager", "22:00", "07:00"))).0,
            Decision::Notify
        );
        assert_eq!(
            decision(route(&card, &at(14), &with("quiet", "22:00", "07:00"))).0,
            Decision::Digest
        );
        // A value nobody knows is treated as balanced.
        assert_eq!(with("loud", "22:00", "07:00"), balanced());
    }

    #[test]
    fn quiet_hours_follow_the_persona_to_the_minute() {
        let card = proposal("heads_up", 80, "now");
        let held = |policy: &Policy, hour, minute| {
            decision(route(&card, &at_time(hour, minute), policy))
                == (Decision::Digest, Some("held: quiet hours"))
        };

        // Across midnight, with minutes: 23:30 to 08:15.
        let late = with("balanced", "23:30", "08:15");
        assert!(!held(&late, 22, 0), "22:00 was quiet only by default");
        assert!(!held(&late, 23, 29));
        assert!(held(&late, 23, 30));
        assert!(held(&late, 0, 0));
        assert!(held(&late, 7, 30), "07:30 is still quiet for this user");
        assert!(held(&late, 8, 14));
        assert!(!held(&late, 8, 15));

        // Within one day: a nap from 13:00 to 15:00.
        let nap = with("balanced", "13:00", "15:00");
        assert!(!held(&nap, 12, 59));
        assert!(held(&nap, 13, 0));
        assert!(held(&nap, 14, 59));
        assert!(!held(&nap, 15, 0));
        assert!(!held(&nap, 3, 0));

        // The same start and end: no quiet hours at all.
        let never = with("balanced", "00:00", "00:00");
        for hour in 0..24 {
            assert!(!held(&never, hour, 0), "hour {hour}");
        }
    }

    #[test]
    fn what_a_stated_rule_asks_for_is_told_whatever_a_model_thinks_of_it() {
        let policy = balanced();
        let stated = |hour, how: Stated| DeliveryState {
            stated: Some(how),
            ..at(hour)
        };
        let default = Stated::default();
        let every_time = Stated {
            each_time: true,
            ..default
        };
        let at_night_too = Stated {
            even_in_quiet_hours: true,
            ..default
        };
        // Importance and urgency a model would never notify with.
        let trivial = proposal("heads_up", 0, "whenever");

        // By day: told.
        assert_eq!(
            decision(route(&trivial, &stated(14, default), &policy)),
            (Decision::Notify, None)
        );
        // In quiet hours: it waits for the morning — unless the rule says
        // "even at night", or it is critical by the usual measure.
        assert_eq!(
            decision(route(&trivial, &stated(23, default), &policy)),
            (Decision::Digest, Some(STATED_HELD))
        );
        assert_eq!(
            decision(route(&trivial, &stated(23, at_night_too), &policy)),
            (Decision::Notify, None)
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 95, "now"),
                &stated(23, default),
                &policy
            )),
            (Decision::Notify, None)
        );
        // While a Focus is on: shown without a sound, or told all the same.
        let focused = |how| DeliveryState {
            focus_on: true,
            ..stated(14, how)
        };
        assert!(matches!(
            route(&trivial, &focused(default), &policy),
            Route::Card {
                decision: Decision::Notify,
                passive: true,
                ..
            }
        ));
        assert!(matches!(
            route(&trivial, &focused(at_night_too), &policy),
            Route::Card {
                decision: Decision::Notify,
                passive: false,
                ..
            }
        ));

        // The same thing said earlier today: merged, unless the rule asks
        // for every time.
        let said_before = |how| DeliveryState {
            same_topic_card: Some("card-1".into()),
            ..stated(14, how)
        };
        assert_eq!(
            route(&trivial, &said_before(default), &policy),
            Route::Merge {
                card_id: "card-1".into()
            }
        );
        assert_eq!(
            decision(route(&trivial, &said_before(every_time), &policy)),
            (Decision::Notify, None)
        );

        // Something the Selu needs an answer to keeps its own way.
        assert_eq!(
            decision(route(
                &proposal("question", 50, "whenever"),
                &stated(23, default),
                &policy
            )),
            (Decision::Ask, None)
        );
        // Without a rule the same proposal is not worth a card.
        assert!(matches!(
            route(&trivial, &at(14), &policy),
            Route::Drop { .. }
        ));
    }
}
