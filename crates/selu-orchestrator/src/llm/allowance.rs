//! How far one turn may go, and how it ends when it gets there.
//!
//! A turn is a number of rounds: the model is called, asks for tools, reads
//! what they answered, and is called again. A task that needs many rounds
//! must be possible; a turn that runs away must not be. So every turn has
//! an [`Allowance`]:
//!
//! - **rounds** it may take, and a little more when it is visibly getting
//!   somewhere (`extend_by`, at most `extensions` times),
//! - **wall time**, not counting the time it waited for the person's yes,
//! - and, when switched on, an early end when it goes in circles
//!   (`stop_when_stuck`): the same call failed three times in a row, three
//!   rounds in a row only repeated what was already answered, or six
//!   rounds in a row brought no new result that worked.
//!
//! Before the rounds run out the model is told how many are left. When the
//! allowance is used up the turn does not fail: the model is asked for one
//! last answer without tools — what was done, what was found, what is still
//! open — and the turn ends *paused* ([`Paused`]). Everything it did is in
//! the conversation, so the person can say "go on" and the next turn carries
//! on with a fresh allowance.
//!
//! Token use is not bounded here: every model call of a turn is recorded
//! under its run (`llm::usage`), and nothing in the server holds a budget
//! against that record. Rounds and wall time are the bounds.
//!
//! What [`Progress`] remembers of a round are hashes of calls and results,
//! never their text, and nothing of it is logged but counts.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::time::Duration;

/// What begins every note the server itself puts in front of the model
/// during a turn. The system prompt says what such a note is.
pub const NOTE_MARK: &str = "[Selu server note]";

/// How far one turn may go.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allowance {
    /// Model rounds the turn may take. `0`: as many as it takes.
    pub rounds: u32,
    /// Rounds added each time the turn is given more because it is getting
    /// somewhere.
    pub extend_by: u32,
    /// How often that may happen. `0`: never.
    pub extensions: u32,
    /// The longest the turn may take, not counting the time it waited for
    /// the person's answer to a question. Checked between rounds: a tool
    /// that is running is never cut off.
    pub wall_time: Option<Duration>,
    /// From how many rounds left on the model is told how many are left.
    pub warn_at: u32,
    /// End the turn early when the same call keeps failing or nothing new
    /// comes back.
    pub stop_when_stuck: bool,
    /// When the allowance is used up, ask the model for a last answer and
    /// end the turn paused. `false`: the turn fails, as it always did.
    pub wrap_up: bool,
}

impl Allowance {
    /// A fixed number of rounds and nothing else: no warning, no more when
    /// it goes well, and a failed turn at the end. What a run nobody
    /// watches gets — it has nobody to give a last answer to.
    pub fn fixed(rounds: u32) -> Self {
        Self {
            rounds,
            extend_by: 0,
            extensions: 0,
            wall_time: None,
            warn_at: 0,
            stop_when_stuck: false,
            wrap_up: false,
        }
    }

    /// The most rounds a turn with this allowance can ever take.
    pub fn most_rounds(&self) -> u32 {
        self.rounds
            .saturating_add(self.extend_by.saturating_mul(self.extensions))
    }
}

/// Why a turn ended before its task was done.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Paused {
    /// Its rounds were used up.
    OutOfSteps,
    /// Its time was used up.
    OutOfTime,
    /// It went in circles: the same call kept failing, or nothing new came
    /// back any more.
    Stuck,
}

impl Paused {
    /// A stable word for the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OutOfSteps => "out_of_steps",
            Self::OutOfTime => "out_of_time",
            Self::Stuck => "stuck",
        }
    }
}

/// The same call failing this often in a row, with no success of it in
/// between, is going in circles.
pub const SAME_FAILURE_STOPS_AT: u32 = 3;
/// So are this many rounds in a row that only repeated what was called
/// and answered before …
pub const STALE_ROUNDS_STOP_AT: u32 = 3;
/// … and this many rounds in a row without one new result that worked:
/// trying something else after a failure is not going in circles, but
/// trying and failing this often is going nowhere.
pub const FRUITLESS_ROUNDS_STOP_AT: u32 = 6;
/// The rounds looked at to tell whether a turn is getting somewhere …
const RECENT_ROUNDS: usize = 6;
/// … and how many of them must have brought something new.
const RECENT_ROUNDS_WITH_NEWS: usize = 4;

/// One tool call of a round and what came of it.
pub struct CallOutcome<'a> {
    pub name: &'a str,
    pub arguments: &'a serde_json::Value,
    pub result: &'a str,
    pub failed: bool,
}

/// What a turn's rounds have brought so far: enough to tell a turn that is
/// getting somewhere from one that goes in circles.
#[derive(Default)]
pub struct Progress {
    /// Every call with what it answered, as one hash.
    seen: HashSet<u64>,
    /// How often in a row each call (name and arguments) has failed.
    failing: HashMap<u64, u32>,
    /// For each of the last rounds: did it bring a new result that worked?
    recent: VecDeque<bool>,
    /// Rounds in a row in which every call and its answer had been seen
    /// before.
    stale_rounds: u32,
    /// Rounds in a row without a new result that worked.
    fruitless_rounds: u32,
    /// The longest row of failures of one and the same call right now.
    same_failure: u32,
}

fn hashed(parts: &[&str]) -> u64 {
    let mut hasher = DefaultHasher::new();
    for part in parts {
        part.hash(&mut hasher);
        // Keeps ("ab", "c") apart from ("a", "bc").
        0xffu8.hash(&mut hasher);
    }
    hasher.finish()
}

impl Progress {
    /// Take in one round. Returns how often in a row the call that failed
    /// most has failed now, counting this round (0 when none of this
    /// round's calls failed).
    pub fn round(&mut self, calls: &[CallOutcome<'_>]) -> u32 {
        let mut news = false;
        let mut anything_new = false;
        let mut worst_now = 0;
        for call in calls {
            let arguments = call.arguments.to_string();
            let the_call = hashed(&[call.name, &arguments]);
            if call.failed {
                let count = self.failing.entry(the_call).or_insert(0);
                *count += 1;
                worst_now = worst_now.max(*count);
            } else {
                self.failing.remove(&the_call);
            }
            // The same call with the same answer as before is nothing new;
            // a failure is new to know, but no result to build on.
            let first_time = self
                .seen
                .insert(hashed(&[call.name, &arguments, call.result]));
            anything_new |= first_time;
            news |= first_time && !call.failed;
        }
        self.same_failure = self.failing.values().copied().max().unwrap_or(0);
        self.stale_rounds = if anything_new {
            0
        } else {
            self.stale_rounds + 1
        };
        self.fruitless_rounds = if news { 0 } else { self.fruitless_rounds + 1 };
        self.recent.push_back(news);
        while self.recent.len() > RECENT_ROUNDS {
            self.recent.pop_front();
        }
        worst_now
    }

    /// The turn goes in circles.
    pub fn stuck(&self) -> bool {
        self.same_failure >= SAME_FAILURE_STOPS_AT
            || self.stale_rounds >= STALE_ROUNDS_STOP_AT
            || self.fruitless_rounds >= FRUITLESS_ROUNDS_STOP_AT
    }

    /// The turn is visibly getting somewhere: most of its last rounds
    /// brought something new, the last one did not come back empty-handed
    /// twice, and no call is failing over and over.
    pub fn getting_somewhere(&self) -> bool {
        self.recent.len() >= RECENT_ROUNDS
            && self.recent.iter().filter(|news| **news).count() >= RECENT_ROUNDS_WITH_NEWS
            && self.fruitless_rounds < 2
            && self.same_failure < 2
    }

    /// For the log: counts, nothing of what was called or answered.
    pub fn counts(&self) -> (u32, u32, u32) {
        (self.same_failure, self.stale_rounds, self.fruitless_rounds)
    }
}

// ── What the model is told ───────────────────────────────────────────────────

/// How many rounds are left.
pub fn steps_left_note(left: u32) -> String {
    if left <= 1 {
        format!(
            "{NOTE_MARK} This is the last step of this turn. Unless one more tool call finishes \
             the task, answer now: what you did, what you found, and what is still open. The \
             person can say \"go on\" and you carry on from here in a new turn."
        )
    } else {
        format!(
            "{NOTE_MARK} {left} steps are left in this turn. Spend them on what matters most and \
             keep the last one for your answer: what you did, what you found, and what is still \
             open. The person can say \"go on\" and you carry on from here in a new turn."
        )
    }
}

/// Most of the time is gone.
pub fn little_time_left_note() -> String {
    format!(
        "{NOTE_MARK} Most of the time for this turn is used. Finish within the next step or two \
         and answer: what you did, what you found, and what is still open. The person can say \
         \"go on\" and you carry on from here in a new turn."
    )
}

/// The same call failed again.
pub fn same_failure_note(times: u32) -> String {
    format!(
        "{NOTE_MARK} The same tool call has now failed {times} times in a row. Do not make it \
         again unchanged: read what it answered, change the call or go another way. If nothing \
         else can be tried, answer and say what stands in the way."
    )
}

/// The turn was given more rounds.
pub fn more_steps_note(left: u32) -> String {
    format!(
        "{NOTE_MARK} You are getting somewhere, so this turn was given more steps: {left} are \
         left now."
    )
}

/// The allowance is used up: the one last answer.
pub fn wrap_up_note(why: Paused) -> String {
    let what_happened = match why {
        Paused::OutOfSteps => "The steps for this turn are used up.",
        Paused::OutOfTime => "The time for this turn is used up.",
        Paused::Stuck => {
            "The work was stopped here because it was not getting anywhere: the same call kept \
             failing, or the last steps brought nothing new."
        }
    };
    let how_to_go_on = match why {
        Paused::Stuck => {
            "Say plainly what did not work and why, as far as the tools said, and ask how they \
             want to go on."
        }
        _ => {
            "Tell them they can say \"go on\" and you continue from exactly here; do not \
             apologise at length."
        }
    };
    format!(
        "{NOTE_MARK} {what_happened} Do NOT call any tool now: a call would not be carried out. \
         Write your answer to the person: what you did, what you found so far (give them the \
         findings themselves, not only that there are some), and what is still open. \
         {how_to_go_on}"
    )
}

/// A turn that follows a paused one.
pub fn continue_note() -> String {
    format!(
        "{NOTE_MARK} Your last turn in this conversation ended before its task was done, and \
         said so. Everything it did is above: the calls it made and what they answered. If the \
         person now asks you to go on, carry on from where it stopped, with a fresh allowance \
         of steps: do not start over and do not repeat calls whose answers you already have, \
         unless what they showed may have changed. If the person asks for something else, do \
         that instead."
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn outcome<'a>(
        name: &'a str,
        arguments: &'a serde_json::Value,
        result: &'a str,
        failed: bool,
    ) -> CallOutcome<'a> {
        CallOutcome {
            name,
            arguments,
            result,
            failed,
        }
    }

    #[test]
    fn a_fixed_allowance_is_the_old_limit_and_nothing_else() {
        let fixed = Allowance::fixed(32);
        assert_eq!(fixed.most_rounds(), 32);
        assert!(!fixed.wrap_up && !fixed.stop_when_stuck);
        assert_eq!((fixed.warn_at, fixed.extensions), (0, 0));
    }

    #[test]
    fn the_same_call_failing_three_times_in_a_row_is_stuck_and_a_success_starts_over() {
        let open = json!({"url": "https://example.org"});
        let mut progress = Progress::default();
        assert_eq!(
            progress.round(&[outcome("reader__open", &open, "boom", true)]),
            1
        );
        assert_eq!(
            progress.round(&[outcome("reader__open", &open, "boom", true)]),
            2
        );
        assert!(!progress.stuck());
        // It worked once: the count starts over.
        progress.round(&[outcome("reader__open", &open, "a page", false)]);
        assert_eq!(
            progress.round(&[outcome("reader__open", &open, "boom", true)]),
            1
        );
        // A different error text is still the same call failing.
        assert_eq!(
            progress.round(&[outcome("reader__open", &open, "bang", true)]),
            2
        );
        assert_eq!(
            progress.round(&[outcome("reader__open", &open, "boom", true)]),
            3
        );
        assert!(progress.stuck());
    }

    #[test]
    fn trying_something_else_after_a_failure_is_not_going_in_circles_until_it_goes_nowhere() {
        let mut progress = Progress::default();
        for n in 0..FRUITLESS_ROUNDS_STOP_AT - 1 {
            let arguments = json!({"selector": format!("#button-{n}")});
            assert_eq!(
                progress.round(&[outcome("reader__click", &arguments, "not found", true)]),
                1
            );
            assert!(!progress.stuck(), "{n}");
        }
        // … but six rounds without one result that worked are going nowhere.
        let arguments = json!({"selector": "#button-x"});
        progress.round(&[outcome("reader__click", &arguments, "not found", true)]);
        assert!(progress.stuck());
        // One that works, and it is under way again.
        progress.round(&[outcome("reader__click", &arguments, "clicked", false)]);
        assert!(!progress.stuck());
    }

    #[test]
    fn rounds_that_repeat_what_was_already_answered_are_stale() {
        let arguments = json!({});
        let mut progress = Progress::default();
        progress.round(&[outcome("reader__snapshot", &arguments, "the page", false)]);
        assert!(!progress.stuck());
        for _ in 0..STALE_ROUNDS_STOP_AT - 1 {
            progress.round(&[outcome("reader__snapshot", &arguments, "the page", false)]);
            assert!(!progress.stuck());
        }
        progress.round(&[outcome("reader__snapshot", &arguments, "the page", false)]);
        assert!(progress.stuck());
        // The same call answering something else is news again.
        progress.round(&[outcome(
            "reader__snapshot",
            &arguments,
            "another page",
            false,
        )]);
        assert!(!progress.stuck());
    }

    #[test]
    fn getting_somewhere_means_most_recent_rounds_brought_something_new() {
        let mut progress = Progress::default();
        let arguments = json!({});
        for n in 0..5 {
            progress.round(&[outcome(
                "reader__open",
                &arguments,
                &format!("page {n}"),
                false,
            )]);
            assert!(!progress.getting_somewhere(), "too few rounds to tell");
        }
        progress.round(&[outcome("reader__open", &arguments, "page 5", false)]);
        assert!(progress.getting_somewhere());
        // One round without news does not change that …
        progress.round(&[outcome("reader__open", &arguments, "page 5", false)]);
        assert!(progress.getting_somewhere());
        // … two in a row do.
        progress.round(&[outcome("reader__open", &arguments, "page 5", false)]);
        assert!(!progress.getting_somewhere());

        // A call that fails again and again is not progress, whatever else is new.
        let mut progress = Progress::default();
        let click = json!({"selector": "#more"});
        for n in 0..6 {
            progress.round(&[
                outcome("reader__open", &arguments, &format!("page {n}"), false),
                outcome("reader__click", &click, "not found", true),
            ]);
        }
        assert!(!progress.getting_somewhere());
    }

    #[test]
    fn every_note_is_marked_as_the_servers_and_says_how_many_are_left() {
        for note in [
            steps_left_note(4),
            steps_left_note(1),
            little_time_left_note(),
            same_failure_note(2),
            more_steps_note(20),
            wrap_up_note(Paused::OutOfSteps),
            wrap_up_note(Paused::OutOfTime),
            wrap_up_note(Paused::Stuck),
            continue_note(),
        ] {
            assert!(note.starts_with(NOTE_MARK), "{note}");
        }
        assert!(steps_left_note(4).contains("4 steps are left"));
        assert!(steps_left_note(1).contains("last step"));
        assert!(more_steps_note(20).contains("20 are"));
        for why in [Paused::OutOfSteps, Paused::OutOfTime, Paused::Stuck] {
            let note = wrap_up_note(why);
            assert!(note.contains("Do NOT call any tool"));
            assert!(note.contains("what you did, what you found so far"));
            assert!(note.contains("what is still open"));
        }
        assert!(wrap_up_note(Paused::OutOfSteps).contains("go on"));
        assert!(continue_note().contains("do not start over"));
    }
}
