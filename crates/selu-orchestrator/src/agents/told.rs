//! What the Selu said on its own, and when things were said, as the model of
//! a later chat turn reads it.
//!
//! A card reaches the chat as a plain assistant message. The run that decided
//! it — the things it was shown, what it read — is not part of the chat, so a
//! later turn would see a claim of its own with nothing behind it. The lines
//! built here go in front of such a message: when it was sent, why, and what
//! it rested on. They are made from what core stored about the card; nothing
//! here knows a skill.

use anyhow::Result;
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use sqlx::SqlitePool;

use crate::agents::noticed::declared_labels;
use crate::services::timestamps::parse_utc;

/// The system-prompt section that explains the lines below to the model.
pub(crate) const PROMPT: &str = "## What you told on your own, and when things were said\n\
Between the user's messages this chat also holds cards: things you told the user on your own \
after looking at what their skills reported, and reminders that were told at the time the user \
had asked for. Each of them begins with a line in square brackets that the system added: when \
it was sent, why you spoke up and what it rested on. You looked at that material in a run of \
your own that is not part of this chat, so not finding it here does not make a card unfounded. \
Stand by your cards: do not take one back, correct it, call it unchecked or tell the user to \
ignore it, unless the user asks about it or the result of a tool you called in this turn shows \
that it was wrong. A reminder marked as told was told at the time given; do not doubt that it \
arrived.\n\n\
Every message of the user begins with a line in square brackets saying when it was sent; your \
replies followed right after the message before them. A time you named in an earlier reply was \
right when you said it — \"I will remind you at 09:11\", said at 09:10, is not a mistake \
because it is 09:13 now. Only \"Current date and time\" is now. The lines in square brackets \
are added for you: never write one yourself and do not mention them.\n\n\
When that line goes on with \"About your card\", the user wrote the message as an answer to \
exactly that card, or pressed the button on it whose words the message is. The line names the \
card by its id; a card that is still in this chat carries the same id in its own line. Take the \
message as being about that card and no other, even when another card has the same title, and \
do not ask which one is meant. The line also says what can still be done with the card. A card \
that is still in front of the user waits for them and counts on their app's icon until it is \
put away. When `put_card_away` is among your tools and what the card needed from the user has \
been dealt with in this exchange, put it away as that tool describes; when you are not sure, \
leave it.";

/// A moment in the user's local time, the same way everywhere in the history.
pub fn local_stamp(at: DateTime<Utc>, tz: Tz) -> String {
    at.with_timezone(&tz)
        .format("%a %Y-%m-%d %H:%M")
        .to_string()
}

const SENT_PREFIX: &str = "[Sent: ";

/// The line in front of a message of the user: when it was sent.
pub fn sent_line(created_at: &str, tz: Tz) -> Option<String> {
    let at = parse_utc(created_at).ok()?;
    Some(format!("{SENT_PREFIX}{}]", local_stamp(at, tz)))
}

/// A user message with its line in front.
pub fn with_sent_line(content: &str, created_at: &str, tz: Tz) -> String {
    match sent_line(created_at, tz) {
        Some(line) => format!("{line}\n{content}"),
        None => content.to_string(),
    }
}

/// A user message that is about a card, with its line in front: when it was
/// sent, and which card it answers (`about`, from [`about_card`]). One line,
/// so [`split_sent_line`] takes it off like any other.
pub fn with_sent_line_about(content: &str, created_at: &str, tz: Tz, about: &str) -> String {
    let sent = parse_utc(created_at)
        .map(|at| local_stamp(at, tz))
        .unwrap_or_else(|_| "at a time that was not kept".to_string());
    format!("{SENT_PREFIX}{sent}. {about}]\n{content}")
}

/// How much of a card's text travels with a message about it when the card
/// itself is not among the messages the turn reads.
const ABOUT_BODY_MAX_CHARS: usize = 400;

/// Which card a message of the user is about, as the model reads it inside
/// the message's own line: the card by id, and what can still be done with
/// it. `in_window`: the card's own message is among the messages this turn
/// reads — then it is only pointed at; otherwise what the card said and
/// what it rested on come along, because the turn cannot see them.
/// `stored_title` is what the message kept of the card, for one that is
/// gone.
///
/// Built from the stored card every time and never written into the
/// message, so the message stays the person's words.
pub async fn about_card(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    stored_title: Option<&str>,
    in_window: bool,
    tz: Tz,
) -> Result<String> {
    let Some(card) = crate::proactive::cards::get(db, user_id, card_id).await? else {
        let title = short(stored_title.unwrap_or_default(), 160);
        return Ok(format!(
            "About your card {card_id}, titled \"{title}\". That card is no longer kept: you \
             cannot read it any more and nothing can be done with it"
        ));
    };
    let mut about = format!(
        "About your card {card_id}, titled \"{}\"",
        short(&card.title, 160)
    );
    if in_window {
        about.push_str(", which is in this chat above");
    } else {
        about.push_str(", which is not among the messages you can read here");
        if let Some(at) = card
            .delivered_at
            .as_deref()
            .or(Some(card.created_at.as_str()))
            .and_then(|at| parse_utc(at).ok())
        {
            about.push_str(&format!("; you sent it on {}", local_stamp(at, tz)));
        }
        let body = short(&card.body_md, ABOUT_BODY_MAX_CHARS);
        if !body.is_empty() {
            about.push_str(&format!("; it said: \"{body}\""));
        }
        let signal_ids = sqlx::query_scalar!(
            "SELECT signal_ids FROM cards WHERE id = ? AND user_id = ?",
            card_id,
            user_id
        )
        .fetch_optional(db)
        .await?
        .unwrap_or_default();
        let basis = basis_of(db, user_id, &signal_ids).await?;
        if !basis.is_empty() {
            about.push_str(&format!("; it rested on: {}", basis_text(&basis, tz)));
        }
    }
    about.push_str(". ");
    if !crate::proactive::cards::OPEN_STATES.contains(&card.status.as_str()) {
        if crate::proactive::cards::put_away_by_the_selu(db, user_id, card_id)
            .await?
            .is_some()
        {
            about.push_str(
                "You have put it away yourself because it was dealt with; it no longer waits \
                 for the user and its buttons are no longer open",
            );
            return Ok(about);
        }
        about.push_str(match card.status.as_str() {
            "acted" => "A button on it has been used; none is open any more",
            "dismissed" => "The user has put it away; its buttons are no longer open",
            "expired" => "Its time has passed; its buttons are no longer open",
            "snoozed" => "The user has put it away until later",
            _ => "Its buttons are no longer open",
        });
        return Ok(about);
    }
    let labels: Vec<String> = card
        .actions
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|action| action.get("label").and_then(|label| label.as_str()))
        .map(|label| format!("\"{}\"", short(label, 60)))
        .collect();
    if labels.is_empty() {
        about.push_str("It is still in front of the user and has no buttons");
    } else {
        about.push_str(&format!(
            "It is still in front of the user, with these buttons they can use: {}",
            labels.join(", ")
        ));
    }
    Ok(about)
}

/// A user message as it was typed, and the line that was put in front of it.
pub fn split_sent_line(text: &str) -> (Option<&str>, &str) {
    if text.starts_with(SENT_PREFIX)
        && let Some((line, rest)) = text.split_once('\n')
        && line.ends_with(']')
    {
        return (Some(line), rest);
    }
    (None, text)
}

fn short(text: &str, max_chars: usize) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() <= max_chars {
        return text;
    }
    let mut cut: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

/// One kind of thing a card rested on.
struct Basis {
    /// What it is, in the words of the skill that reported it.
    what: String,
    /// The skill it came from, when that says more than `what`.
    from: Option<String>,
    count: usize,
    latest: Option<DateTime<Utc>>,
}

/// What the card's signals were, grouped by kind, in the words their
/// providers declared.
async fn basis_of(db: &SqlitePool, user_id: &str, signal_ids: &str) -> Result<Vec<Basis>> {
    let rows = sqlx::query!(
        r#"SELECT g.provider_id, g.kind, g.received_at, s.name AS "source_name?"
           FROM signals g LEFT JOIN sources s ON s.id = g.source_id
           WHERE g.user_id = ? AND g.id IN (SELECT value FROM json_each(?))
           ORDER BY g.received_at, g.rowid"#,
        user_id,
        signal_ids
    )
    .fetch_all(db)
    .await?;
    let mut groups: Vec<((String, String), Basis)> = Vec::new();
    for row in rows {
        let received = parse_utc(&row.received_at).ok();
        let key = (row.provider_id.clone(), row.kind.clone());
        if let Some((_, basis)) = groups.iter_mut().find(|(known, _)| *known == key) {
            basis.count += 1;
            basis.latest = basis.latest.max(received);
            continue;
        }
        let of_kind = declared_labels(db, &row.provider_id, Some(&row.kind)).await?;
        let of_provider = declared_labels(db, &row.provider_id, None).await?;
        let from = of_provider
            .map(|declared| declared.label.0)
            .or(row.source_name)
            .filter(|name| !name.trim().is_empty());
        let what = match of_kind {
            Some(declared) => declared
                .seen_in
                .map(|seen_in| seen_in.0)
                .unwrap_or(declared.label.0),
            // A provider that declared nothing: the kind as it is stored.
            None => row.kind.clone(),
        };
        let from = from.filter(|from| *from != what);
        groups.push((
            key,
            Basis {
                what,
                from,
                count: 1,
                latest: received,
            },
        ));
    }
    Ok(groups.into_iter().map(|(_, basis)| basis).collect())
}

fn basis_text(basis: &[Basis], tz: Tz) -> String {
    basis
        .iter()
        .map(|basis| {
            let mut text = if basis.count > 1 {
                format!("{} × {}", basis.count, short(&basis.what, 80))
            } else {
                short(&basis.what, 80)
            };
            match (&basis.from, basis.latest) {
                (Some(from), Some(at)) => text.push_str(&format!(
                    " (from {}, reported {})",
                    short(from, 80),
                    local_stamp(at, tz)
                )),
                (Some(from), None) => text.push_str(&format!(" (from {})", short(from, 80))),
                (None, Some(at)) => text.push_str(&format!(" (reported {})", local_stamp(at, tz))),
                (None, None) => {}
            }
            text
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The line in front of a card in the chat history: that it is the Selu's
/// own, when it was sent, why, and what it rested on. `None` when the card
/// is gone — the message then stands as it is.
///
/// `answered`: a message of the user in the same window is about this very
/// card. The line then names the card by its id, the way that message's line
/// does, so the two are matched exactly and not by title.
pub async fn card_line(
    db: &SqlitePool,
    user_id: &str,
    card_id: &str,
    sent_at: &str,
    tz: Tz,
    answered: bool,
) -> Result<Option<String>> {
    let named = if answered {
        format!(" {card_id}")
    } else {
        String::new()
    };
    let Some(card) = sqlx::query!(
        "SELECT kind, why, topic_key, decision, signal_ids, run_id, rule_id FROM cards
         WHERE id = ? AND user_id = ?",
        card_id,
        user_id
    )
    .fetch_optional(db)
    .await?
    else {
        return Ok(None);
    };
    let when = parse_utc(sent_at)
        .map(|at| format!(" on {}", local_stamp(at, tz)))
        .unwrap_or_default();

    // A reminder is told by core, in the user's words, at the time they chose.
    if card.topic_key.starts_with("reminder:") {
        return Ok(Some(format!(
            "[Reminder{named} — told to the user{when}, at the time they had asked to be reminded. \
             It has been told.]"
        )));
    }

    let told = match card.decision.as_str() {
        "notify" | "ask" => "the user was notified",
        "digest" => "kept for the user's next briefing",
        _ => "shown to the user without a notification",
    };
    let mut line = format!("[Card{named} — you sent this on your own{when}; {told}.");
    let why = short(&card.why, 300);
    if !why.is_empty() {
        line.push_str(&format!(" Why you spoke up: \"{why}\"."));
    }
    let basis = basis_of(db, user_id, &card.signal_ids).await?;
    if !basis.is_empty() {
        line.push_str(&format!(
            " It rested on: {}. You read this in a look of your own at the time; that look \
             is not part of this chat.",
            basis_text(&basis, tz)
        ));
    } else if card.rule_id.is_none() && card.run_id.is_some() {
        line.push_str(
            " It came from a look of your own at what you know about the user's day; that \
             look is not part of this chat.",
        );
    }
    if card.rule_id.is_some() {
        line.push_str(" A rule of the user's asks for this to be told.");
    }
    line.push(']');
    Ok(Some(line))
}

#[cfg(test)]
mod tests;
