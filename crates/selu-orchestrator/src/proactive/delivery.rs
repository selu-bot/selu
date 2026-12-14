//! Notify now, hold, ask, or drop.
//!
//! The model proposes; a deterministic policy disposes. Nothing a model says
//! can get past quiet hours or the daily budget.

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveTime, TimeZone, Timelike, Utc};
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
    /// From this importance an urgent card notifies even in quiet hours and
    /// over budget.
    pub critical_from: i64,
    /// Notifications per local day.
    pub daily_budget: i64,
}

/// The one table of the delivery policy's numbers, so they can be tuned in
/// one place. `proactivity` is the user's only knob: it picks a row.
pub const PROACTIVITY_LEVELS: [ProactivityLevel; 3] = [
    ProactivityLevel {
        proactivity: "quiet",
        notify_from: 80,
        critical_from: 95,
        daily_budget: 3,
    },
    ProactivityLevel {
        proactivity: "balanced",
        notify_from: 65,
        critical_from: 90,
        daily_budget: 6,
    },
    ProactivityLevel {
        proactivity: "eager",
        notify_from: 50,
        critical_from: 85,
        daily_budget: 12,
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
    /// From this importance an urgent card notifies even in quiet hours and
    /// over budget.
    pub critical_from: i64,
    /// Notifications per local day.
    pub daily_budget: i64,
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
            daily_budget: level.daily_budget,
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
    /// Notifications already sent on the user's local day.
    pub notified_today: i64,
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
        // Something the Selu needs from the user is always delivered and
        // never counted against the budget.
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
    if state.notified_today >= policy.daily_budget && !critical {
        return card(Decision::Digest, Some("held: budget"));
    }
    card(Decision::Notify, None)
}

/// The start of the user's local day.
fn local_midnight(now: DateTime<Utc>, tz: Tz) -> DateTime<Utc> {
    let local_date = now.with_timezone(&tz).date_naive();
    tz.from_local_datetime(&local_date.and_time(NaiveTime::MIN))
        .earliest()
        .map(|midnight| midnight.with_timezone(&Utc))
        .unwrap_or(now - Duration::hours(24))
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
    let day_start = to_rfc3339_utc(local_midnight(now, tz));
    let notified_today: i64 = sqlx::query_scalar!(
        r#"SELECT COUNT(*) as "count!: i64" FROM cards WHERE user_id = ? AND decision = 'notify' AND created_at >= ?"#,
        user_id,
        day_start
    )
    .fetch_one(db)
    .await?;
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
        notified_today,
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

    fn at(hour: u32, notified_today: i64) -> DeliveryState {
        DeliveryState {
            local_minute: hour * 60,
            notified_today,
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
            notified_today: 0,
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
                &at(14, 0),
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
                    &at(hour, 0),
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
                    &at(hour, 0),
                    &balanced()
                ))
                .0,
                Decision::Notify,
                "hour {hour}"
            );
        }
        // Only what is critical gets through the night.
        assert_eq!(
            decision(route(
                &proposal("heads_up", 95, "now"),
                &at(3, 0),
                &balanced()
            ))
            .0,
            Decision::Notify
        );
    }

    #[test]
    fn the_daily_budget_holds_everything_but_the_critical() {
        let spent = at(14, balanced().daily_budget);
        assert_eq!(
            decision(route(&proposal("heads_up", 80, "now"), &spent, &balanced())),
            (Decision::Digest, Some("held: budget"))
        );
        assert_eq!(
            decision(route(&proposal("heads_up", 92, "now"), &spent, &balanced())).0,
            Decision::Notify
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 80, "now"),
                &at(14, balanced().daily_budget - 1),
                &balanced()
            ))
            .0,
            Decision::Notify
        );
    }

    #[test]
    fn what_can_wait_or_matters_little_is_held_or_dropped() {
        assert_eq!(
            decision(route(
                &proposal("heads_up", 95, "today"),
                &at(14, 0),
                &balanced()
            ))
            .0,
            Decision::Digest
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 95, "whenever"),
                &at(14, 0),
                &balanced()
            ))
            .0,
            Decision::Digest
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 50, "now"),
                &at(14, 0),
                &balanced()
            )),
            (
                Decision::Digest,
                Some("held: not important enough to interrupt")
            )
        );
        assert_eq!(
            route(&proposal("heads_up", 10, "now"), &at(14, 0), &balanced()),
            Route::Drop {
                note: "not important enough to mention"
            }
        );
    }

    #[test]
    fn the_same_topic_within_a_day_merges_instead_of_repeating() {
        let mut state = at(14, 0);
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
        let night_over_budget = at(3, 99);
        assert_eq!(
            decision(route(
                &proposal("question", 30, "whenever"),
                &night_over_budget,
                &balanced()
            ))
            .0,
            Decision::Ask
        );
        assert_eq!(
            decision(route(
                &proposal("approval", 30, "today"),
                &night_over_budget,
                &balanced()
            ))
            .0,
            Decision::Ask
        );
        assert_eq!(
            decision(route(&proposal("done", 99, "now"), &at(14, 0), &balanced())).0,
            Decision::Silent
        );
    }

    #[test]
    fn the_local_day_starts_at_local_midnight() {
        let berlin: Tz = "Europe/Berlin".parse().unwrap();
        let now = Utc.with_ymd_and_hms(2030, 5, 6, 0, 30, 0).unwrap();
        // 00:30 UTC is 02:30 in Berlin: the day began at 22:00 UTC.
        assert_eq!(
            local_midnight(now, berlin).to_rfc3339(),
            "2030-05-05T22:00:00+00:00"
        );
    }

    #[test]
    fn each_proactivity_level_has_its_own_thresholds_and_budget() {
        // The plan's table: notify threshold, critical threshold, daily budget.
        for (proactivity, notify_from, critical_from, daily_budget) in [
            ("quiet", 80, 95, 3),
            ("balanced", 65, 90, 6),
            ("eager", 50, 85, 12),
        ] {
            let policy = with(proactivity, "22:00", "07:00");
            assert_eq!(
                (
                    policy.notify_from,
                    policy.critical_from,
                    policy.daily_budget
                ),
                (notify_from, critical_from, daily_budget),
                "{proactivity}"
            );
            // The rest is the same for everybody.
            assert_eq!((policy.drop_below, policy.topic_dedup_hours), (20, 24));

            let urgent = |importance| proposal("heads_up", importance, "now");
            // Just under the notify threshold it is held, at the threshold it notifies.
            assert_eq!(
                decision(route(&urgent(notify_from - 1), &at(14, 0), &policy)),
                (
                    Decision::Digest,
                    Some("held: not important enough to interrupt")
                ),
                "{proactivity}"
            );
            assert_eq!(
                decision(route(&urgent(notify_from), &at(14, 0), &policy)).0,
                Decision::Notify,
                "{proactivity}"
            );
            // The budget holds what is under the critical threshold.
            assert_eq!(
                decision(route(
                    &urgent(critical_from - 1),
                    &at(14, daily_budget),
                    &policy
                )),
                (Decision::Digest, Some("held: budget")),
                "{proactivity}"
            );
            assert_eq!(
                decision(route(
                    &urgent(notify_from),
                    &at(14, daily_budget - 1),
                    &policy
                ))
                .0,
                Decision::Notify,
                "{proactivity}"
            );
            // Only the critical gets through the night and past the budget.
            assert_eq!(
                decision(route(&urgent(critical_from - 1), &at(3, 0), &policy)),
                (Decision::Digest, Some("held: quiet hours")),
                "{proactivity}"
            );
            assert_eq!(
                decision(route(&urgent(critical_from), &at(3, daily_budget), &policy)).0,
                Decision::Notify,
                "{proactivity}"
            );
        }
        // The same card is told by an eager Selu and held by a quiet one.
        let card = proposal("heads_up", 60, "now");
        assert_eq!(
            decision(route(&card, &at(14, 0), &with("eager", "22:00", "07:00"))).0,
            Decision::Notify
        );
        assert_eq!(
            decision(route(&card, &at(14, 0), &with("quiet", "22:00", "07:00"))).0,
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
