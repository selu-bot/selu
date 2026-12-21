//! What is worth telling a person, said once for every step that judges.
//!
//! The cheap tier and the closer look both decide whether something reaches
//! the person. Both read the same sentences about what concerns a person's
//! own life, so that a kind of thing is judged the same wherever it came
//! from: a mail, a school platform, a messenger or something core has never
//! heard of. Nothing in here names a skill, a sender or a kind.

/// The sentences about a person's own affairs, for use inside `concat!`.
/// `$who` is how the surrounding prompt calls the person ("this person",
/// "the user").
macro_rules! own_affairs {
    ($who:literal) => {
        concat!(
            "Own affairs: some things are about the own life of ",
            $who,
            ", and they want to hear of them even when a system sent them, nothing is asked \
of them and the sender has no name. That something is automatic says how it was sent, not \
whether it matters. Their own affairs are: what a school, a nursery, a doctor or a club sends \
about their child or about someone they care for; their own money — their pay and a payslip, \
money that arrived or was taken, an invoice or a bill, a reminder to pay, a refund, tax; their \
health; their home, their contracts and their insurance; an authority or a court; a booking or \
an appointment of theirs that changed. Such a thing is worth telling on the day it arrives, \
once: the first notice of it, not every further automatic step of the same thing. What only \
confirms something they did themselves a moment ago — a receipt for what they just bought, an \
order or a shipping notice — can wait for the summary. A message that a real person wrote to \
them personally is never thrown away, even when it asks for nothing: it is kept for the summary \
at least. Not their own affairs, however the sender words it: advertising and offers, also from \
a company they are a customer of; newsletters, surveys and job alerts; notices from social \
networks; status notices of services and tools that need nothing from them."
        )
    };
}
pub(crate) use own_affairs;

/// How readily a person wants to be told, in the words the cheap tier is
/// given. `proactivity` is the persona's setting.
pub fn speaks_up(proactivity: &str) -> &'static str {
    match proactivity {
        "quiet" => "rarely",
        "eager" => "often",
        _ => "normal",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_sentences_reach_the_cheap_tier_and_the_closer_look() {
        let cheap = own_affairs!("this person");
        let closer = own_affairs!("the user");
        for text in [cheap, closer] {
            for part in [
                "even when a system sent them, nothing is asked of them and the sender has no name",
                "what a school, a nursery, a doctor or a club sends about their child",
                "their pay and a payslip",
                "an invoice or a bill, a reminder to pay",
                "A message that a real person wrote to them personally is never thrown away",
                "advertising and offers, also from a company they are a customer of",
            ] {
                assert!(text.contains(part), "{part}");
            }
        }
        assert!(crate::proactive::triage::TIER1_SYSTEM.contains(cheap));
        assert!(crate::agents::context::PROACTIVE_PROMPT.contains(closer));
        // No way a thing arrives is named: the sentences hold for all of them.
        for word in ["mail", "messenger", "platform", "inbox"] {
            assert!(!cheap.to_lowercase().contains(word), "{word}");
        }
    }

    #[test]
    fn how_often_it_speaks_up_is_said_in_three_words() {
        assert_eq!(speaks_up("quiet"), "rarely");
        assert_eq!(speaks_up("balanced"), "normal");
        assert_eq!(speaks_up("eager"), "often");
        assert_eq!(speaks_up("something new"), "normal");
    }
}
