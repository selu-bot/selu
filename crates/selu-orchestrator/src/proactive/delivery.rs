//! Notify now, hold, ask, or drop.
//!
//! The model proposes; a deterministic policy disposes. Nothing a model says
//! can get past quiet hours or the daily budget.

use anyhow::Result;
use chrono::{DateTime, Duration, NaiveTime, TimeZone, Timelike, Utc};
use chrono_tz::Tz;
use sqlx::SqlitePool;

use crate::proactive::cards::Proposal;
use crate::services::timestamps::to_rfc3339_utc;

/// The numbers of the delivery policy, in one place so they can be tuned.
/// These are the `balanced` values; they become per-user with the persona.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// Below this importance no card is made at all.
    pub drop_below: i64,
    /// From this importance an urgent card notifies.
    pub notify_from: i64,
    /// From this importance an urgent card notifies even in quiet hours and
    /// over budget.
    pub critical_from: i64,
    /// Notifications per local day. Kept low while usage is not accounted for.
    pub daily_budget: i64,
    /// Quiet hours in the user's local time: `[start, end)`, across midnight.
    pub quiet_start_hour: u32,
    pub quiet_end_hour: u32,
    /// The same topic is not announced again within this many hours.
    pub topic_dedup_hours: i64,
}

pub const POLICY: Policy = Policy {
    drop_below: 20,
    notify_from: 65,
    critical_from: 90,
    daily_budget: 6,
    quiet_start_hour: 22,
    quiet_end_hour: crate::proactive::QUIET_HOURS_END,
    topic_dedup_hours: 24,
};

impl Policy {
    pub fn in_quiet_hours(&self, local_hour: u32) -> bool {
        if self.quiet_start_hour > self.quiet_end_hour {
            local_hour >= self.quiet_start_hour || local_hour < self.quiet_end_hour
        } else {
            local_hour >= self.quiet_start_hour && local_hour < self.quiet_end_hour
        }
    }
}

/// What the policy needs to know about the moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveryState {
    /// The hour of day where the user is.
    pub local_hour: u32,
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
    if policy.in_quiet_hours(state.local_hour) && !critical {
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
        local_hour: now.with_timezone(&tz).hour(),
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
            local_hour: hour,
            notified_today,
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
            decision(route(&proposal("heads_up", 80, "now"), &at(14, 0), &POLICY)),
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
                    &POLICY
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
                    &POLICY
                ))
                .0,
                Decision::Notify,
                "hour {hour}"
            );
        }
        // Only what is critical gets through the night.
        assert_eq!(
            decision(route(&proposal("heads_up", 95, "now"), &at(3, 0), &POLICY)).0,
            Decision::Notify
        );
    }

    #[test]
    fn the_daily_budget_holds_everything_but_the_critical() {
        let spent = at(14, POLICY.daily_budget);
        assert_eq!(
            decision(route(&proposal("heads_up", 80, "now"), &spent, &POLICY)),
            (Decision::Digest, Some("held: budget"))
        );
        assert_eq!(
            decision(route(&proposal("heads_up", 92, "now"), &spent, &POLICY)).0,
            Decision::Notify
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 80, "now"),
                &at(14, POLICY.daily_budget - 1),
                &POLICY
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
                &POLICY
            ))
            .0,
            Decision::Digest
        );
        assert_eq!(
            decision(route(
                &proposal("heads_up", 95, "whenever"),
                &at(14, 0),
                &POLICY
            ))
            .0,
            Decision::Digest
        );
        assert_eq!(
            decision(route(&proposal("heads_up", 50, "now"), &at(14, 0), &POLICY)),
            (
                Decision::Digest,
                Some("held: not important enough to interrupt")
            )
        );
        assert_eq!(
            route(&proposal("heads_up", 10, "now"), &at(14, 0), &POLICY),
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
            route(&proposal("heads_up", 99, "now"), &state, &POLICY),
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
                &POLICY
            ))
            .0,
            Decision::Ask
        );
        assert_eq!(
            decision(route(
                &proposal("approval", 30, "today"),
                &night_over_budget,
                &POLICY
            ))
            .0,
            Decision::Ask
        );
        assert_eq!(
            decision(route(&proposal("done", 99, "now"), &at(14, 0), &POLICY)).0,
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
}
