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
}

/// The one table of the delivery policy's numbers, so they can be tuned in
/// one place. `proactivity` is the user's only knob: it picks a row.
pub const PROACTIVITY_LEVELS: [ProactivityLevel; 3] = [
    ProactivityLevel {
        proactivity: "quiet",
        notify_from: 80,
        critical_from: 95,
    },
    ProactivityLevel {
        proactivity: "balanced",
        notify_from: 65,
        critical_from: 90,
    },
    ProactivityLevel {
        proactivity: "eager",
        notify_from: 50,
        critical_from: 85,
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
}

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
    },
}

/// The delivery policy. Pure: the same proposal at the same moment always
/// gets the same answer.
pub fn route(proposal: &Proposal, state: &DeliveryState, policy: &Policy) -> Route {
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
    let card = |decision, note| Route::Card { decision, note };
    match proposal.kind.as_str() {
        // Something the Selu needs from the user is always delivered.
        "approval" | "question" => return card(Decision::Ask, None),
        // An action already taken is shown, not announced.
        "done" => return card(Decision::Silent, None),
        _ => {}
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
    if policy.in_quiet_hours(state.local_minute) && !critical {
        return card(Decision::Digest, Some("held: quiet hours"));
    }
    card(Decision::Notify, None)
}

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
    Ok(DeliveryState {
        local_minute: minute_of_day(now.with_timezone(&tz).time()),
        same_topic_card,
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
        }
    }

    fn at(hour: u32) -> DeliveryState {
        DeliveryState {
            local_minute: hour * 60,
            same_topic_card: None,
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
            same_topic_card: None,
        }
    }

    fn decision(route: Route) -> (Decision, Option<&'static str>) {
        match route {
            Route::Card { decision, note } => (decision, note),
            other => panic!("expected a card, got {other:?}"),
        }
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
        assert_eq!(
            decision(route(
                &proposal("heads_up", 95, "today"),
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
}
