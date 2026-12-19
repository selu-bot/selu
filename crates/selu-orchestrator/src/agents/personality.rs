/// User fact extraction: auto-extracts facts about users from conversations
/// and stores them in the `user_profile` table.
///
/// Profile facts are always injected into agent context unconditionally,
/// ensuring the agent always knows who the user is.
use anyhow::Result;
use serde::Deserialize;
use sqlx::SqlitePool;
use tracing::{debug, warn};

use crate::agents::profile;
use crate::llm::provider::{ChatMessage, LlmResponse};
use crate::permissions::store::CredentialStore;

/// Added when the user's words were recognised from speech.
const SPOKEN_CARE: &str = r#"
CAREFUL: the user's side of this conversation was SPOKEN and written down by a speech recogniser. It can mishear, especially names of people and places, numbers, dates, and words from another language. Therefore:
- Extract only what is stated plainly and makes sense in context.
- Do NOT extract a fact that hinges on a name, a number, a date or a spelling unless the assistant's reply repeats it and the user did not correct it.
- Ignore fragments, half sentences and anything that reads like a recognition error.
- When in doubt, extract nothing.
"#;

/// What the model that extracts facts is told. A spoken exchange is
/// read with more care: a speech recogniser mishears.
fn extraction_prompt(existing_summary: &str, lang_name: &str, spoken: bool) -> String {
    format!(
        r#"You extract facts about a user from conversations. Facts are persistent things about the user such as their name, where they live, what they like, their job, hobbies, family, preferences, etc.

Analyse the following conversation and identify NEW facts about the user. Only include facts that are:
- Genuinely about the user as a person (not about the current task)
- Persistent (not temporary states like "I'm tired right now")
- Not already known (see existing facts below)

Existing facts:
{existing}

Respond with a JSON array. Each element must have:
- "category": one of "personal", "preferences", "location", "work", "other"
- "fact": a short, clear statement in {lang} (e.g. "Name is Jan", "Lives in Berlin", "Prefers dark mode")

IMPORTANT: Always write the facts in {lang}. This is the user's preferred language.

If there are NO new facts to extract, respond with an empty array: []
{spoken_care}
Respond ONLY with the JSON array, nothing else."#,
        existing = if existing_summary.is_empty() {
            "(none yet)"
        } else {
            existing_summary
        },
        lang = lang_name,
        spoken_care = if spoken { SPOKEN_CARE } else { "" },
    )
}

// ── Auto-extraction ───────────────────────────────────────────────────────────

/// Extract personality facts from a conversation exchange.
///
/// Called as a background task after each turn. Uses the utility model
/// to analyse the conversation and extract new facts.
///
/// This is best-effort: failures are logged but never block the turn.
pub async fn extract_from_conversation(
    db: &SqlitePool,
    creds: &CredentialStore,
    user_id: &str,
    agent_id: &str,
    user_message: &str,
    assistant_reply: &str,
    user_language: &str,
    spoken: bool,
) -> Result<()> {
    // Skip very short exchanges (unlikely to contain personality info)
    if user_message.len() < 10 {
        return Ok(());
    }

    // Load existing profile facts to avoid duplicates
    let existing = profile::list_facts(db, user_id, 100)
        .await
        .unwrap_or_default();
    let existing_summary: String = existing
        .iter()
        .map(|f| format!("- [{}] {}", f.category, f.fact))
        .collect::<Vec<_>>()
        .join("\n");

    // A helper call: the utility model, or the main model while none is set.
    let provider = crate::llm::usage::utility_provider(
        db,
        creds,
        crate::llm::usage::purpose::EXTRACT,
        Some(user_id),
        None,
    )
    .await?;

    let lang_name = match user_language {
        "de" => "German",
        "en" => "English",
        _ => "German",
    };

    let system_prompt = extraction_prompt(&existing_summary, lang_name, spoken);

    let messages = vec![
        ChatMessage::system(system_prompt),
        ChatMessage::user(format!(
            "User: {}\n\nAssistant: {}",
            user_message, assistant_reply
        )),
    ];

    let response = provider.chat(&messages, &[], 0.1).await?;

    let text = match response {
        LlmResponse::Text(t) => t,
        _ => return Ok(()), // Unexpected tool call response
    };

    // Parse the JSON response
    let text = text.trim();

    // Handle markdown code fences
    let json_str = if text.starts_with("```") {
        text.lines()
            .skip(1)
            .take_while(|l| !l.starts_with("```"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text.to_string()
    };

    #[derive(Deserialize)]
    struct ExtractedFact {
        category: String,
        fact: String,
    }

    let facts: Vec<ExtractedFact> = match serde_json::from_str(&json_str) {
        Ok(f) => f,
        Err(e) => {
            debug!("Failed to parse personality extraction response: {e}");
            return Ok(());
        }
    };

    if facts.is_empty() {
        return Ok(());
    }

    // Validate categories and store them in the always-available user profile.
    let valid_categories = ["personal", "preferences", "location", "work", "other"];
    let mut stored = 0;
    for fact in facts {
        let cat = if valid_categories.contains(&fact.category.as_str()) {
            &fact.category
        } else {
            "other"
        };

        if fact.fact.trim().is_empty() {
            continue;
        }

        if let Err(e) =
            profile::add_fact(db, user_id, fact.fact.trim(), cat, "auto", agent_id).await
        {
            warn!("Failed to store extracted fact: {e}");
        } else {
            stored += 1;
        }
    }

    if stored > 0 {
        debug!(user_id = %user_id, count = stored, "Extracted user facts from conversation");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_recognised_from_speech_is_learned_from_with_care() {
        let written = extraction_prompt("", "English", false);
        let spoken = extraction_prompt("", "English", true);
        assert!(!written.contains("speech recogniser"));
        assert!(spoken.contains("SPOKEN and written down by a speech recogniser"));
        assert!(spoken.contains("When in doubt, extract nothing."));
        // Everything else about the task stays as it is.
        assert_eq!(spoken.replace(SPOKEN_CARE, ""), written);
    }

    #[test]
    fn test_parse_extraction_response() {
        let json = r#"[{"category": "personal", "fact": "Name is Jan"}, {"category": "location", "fact": "Lives in Berlin"}]"#;

        #[derive(Deserialize)]
        struct ExtractedFact {
            category: String,
            fact: String,
        }

        let facts: Vec<ExtractedFact> = serde_json::from_str(json).unwrap();
        assert_eq!(facts.len(), 2);
        assert_eq!(facts[0].category, "personal");
        assert_eq!(facts[0].fact, "Name is Jan");
        assert_eq!(facts[1].category, "location");
        assert_eq!(facts[1].fact, "Lives in Berlin");
    }

    #[test]
    fn test_parse_empty_response() {
        let json = "[]";

        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct ExtractedFact {
            category: String,
            fact: String,
        }

        let facts: Vec<ExtractedFact> = serde_json::from_str(json).unwrap();
        assert!(facts.is_empty());
    }

    #[test]
    fn test_parse_code_fenced_response() {
        let text = "```json\n[{\"category\": \"personal\", \"fact\": \"Name is Jan\"}]\n```";

        let json_str: String = text
            .lines()
            .skip(1)
            .take_while(|l| !l.starts_with("```"))
            .collect::<Vec<_>>()
            .join("\n");

        #[derive(Deserialize)]
        #[allow(dead_code)]
        struct ExtractedFact {
            category: String,
            fact: String,
        }

        let facts: Vec<ExtractedFact> = serde_json::from_str(&json_str).unwrap();
        assert_eq!(facts.len(), 1);
        assert_eq!(facts[0].fact, "Name is Jan");
    }
}
