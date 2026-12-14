/// User profile: persistent facts about the user (name, location, preferences,
/// hobbies, family, etc.) that are **always** injected into agent context.
///
/// Unlike agent memory (BM25/search-gated), profile facts are unconditionally
/// available to every agent on every turn — the agent always knows who the user is.
use anyhow::{Context, Result};
use serde::Deserialize;
use sqlx::SqlitePool;
use tracing::{debug, info, warn};
use uuid::Uuid;

use crate::llm::provider::{ChatMessage, LlmResponse};
use crate::permissions::store::CredentialStore;

// ── Data types ───────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct ProfileFact {
    pub id: String,
    pub user_id: String,
    pub fact: String,
    pub category: String,
    pub source: String,
    pub agent_id: String,
    pub created_at: String,
    pub updated_at: String,
}

// ── CRUD ─────────────────────────────────────────────────────────────────────

pub async fn list_facts(db: &SqlitePool, user_id: &str, limit: i64) -> Result<Vec<ProfileFact>> {
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            String,
            String,
            String,
            String,
            String,
            String,
        ),
    >(
        r#"SELECT id, user_id, fact_text, category, source, agent_id, created_at, updated_at
           FROM user_profile
           WHERE user_id = ?
           ORDER BY updated_at DESC, created_at DESC
           LIMIT ?"#,
    )
    .bind(user_id)
    .bind(limit)
    .fetch_all(db)
    .await
    .context("Failed to list profile facts")?;

    Ok(rows
        .into_iter()
        .map(
            |(id, user_id, fact, category, source, agent_id, created_at, updated_at)| ProfileFact {
                id,
                user_id,
                fact,
                category,
                source,
                agent_id,
                created_at,
                updated_at,
            },
        )
        .collect())
}

pub async fn add_fact(
    db: &SqlitePool,
    user_id: &str,
    fact: &str,
    category: &str,
    source: &str,
    agent_id: &str,
) -> Result<String> {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO user_profile (id, user_id, fact_text, category, source, agent_id) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(user_id)
    .bind(fact)
    .bind(category)
    .bind(source)
    .bind(agent_id)
    .execute(db)
    .await
    .context("Failed to add profile fact")?;

    debug!(user_id = %user_id, category = %category, "Added profile fact");
    Ok(id)
}

pub async fn update_fact(
    db: &SqlitePool,
    user_id: &str,
    fact_id: &str,
    fact: &str,
    category: &str,
) -> Result<bool> {
    let result = sqlx::query(
        "UPDATE user_profile SET fact_text = ?, category = ?, updated_at = datetime('now')          WHERE id = ? AND user_id = ?",
    )
    .bind(fact)
    .bind(category)
    .bind(fact_id)
    .bind(user_id)
    .execute(db)
    .await
    .context("Failed to update profile fact")?;

    Ok(result.rows_affected() > 0)
}

pub async fn delete_fact(db: &SqlitePool, user_id: &str, fact_id: &str) -> Result<bool> {
    let result = sqlx::query("DELETE FROM user_profile WHERE id = ? AND user_id = ?")
        .bind(fact_id)
        .bind(user_id)
        .execute(db)
        .await
        .context("Failed to delete profile fact")?;

    Ok(result.rows_affected() > 0)
}

// ── Context injection ────────────────────────────────────────────────────────

/// Build the "## About this user" context block from profile facts.
///
/// Returns `None` if there are no facts.  Loads up to [`MAX_PER_CATEGORY`]
/// facts per category so that no single category can crowd out others.
const CATEGORIES: &[&str] = &["personal", "preferences", "location", "work", "other"];
const MAX_PER_CATEGORY: usize = 10;

pub async fn build_context_block(db: &SqlitePool, user_id: &str) -> Result<Option<String>> {
    // Load generously, then balance across categories in Rust.
    let all_facts = list_facts(db, user_id, 200).await?;
    if all_facts.is_empty() {
        return Ok(None);
    }

    let mut ctx = String::from("## About this user\n\n");
    ctx.push_str(
        "These are known facts about this user. Use them naturally when relevant, but do not repeat them back to the user.\n\n",
    );

    for &cat in CATEGORIES {
        let mut count = 0usize;
        for fact in &all_facts {
            let effective_cat = if fact.category.is_empty() {
                "other"
            } else {
                &fact.category
            };
            if effective_cat != cat {
                continue;
            }
            let label = category_label(cat);
            ctx.push_str(&format!("- [{}] {}\n", label, fact.fact));
            count += 1;
            if count >= MAX_PER_CATEGORY {
                break;
            }
        }
    }

    Ok(Some(ctx))
}

fn category_label(cat: &str) -> &'static str {
    match cat {
        "personal" => "Personal",
        "preferences" => "Preferences",
        "location" => "Location",
        "work" => "Work & Skills",
        _ => "Other",
    }
}

// ── Periodic optimization ────────────────────────────────────────────────────

/// Minimum number of facts before optimization kicks in.  Below this there is
/// nothing meaningful to consolidate.
const OPTIMIZE_MIN_FACTS: usize = 5;

/// Run optimization for every user that has profile facts.
pub async fn run_optimization(db: &SqlitePool, creds: &CredentialStore) -> Result<()> {
    let user_ids: Vec<String> = sqlx::query_scalar("SELECT DISTINCT user_id FROM user_profile")
        .fetch_all(db)
        .await
        .context("Failed to list users with profile facts")?;

    for user_id in &user_ids {
        if let Err(e) = optimize_facts(db, creds, user_id).await {
            warn!(user_id = %user_id, "Profile optimization failed (non-fatal): {e}");
        }
    }

    Ok(())
}

/// Use an LLM to deduplicate, recategorize and consolidate profile facts for
/// a single user.  Replaces existing facts with the optimized set in a single
/// transaction.
async fn optimize_facts(db: &SqlitePool, creds: &CredentialStore, user_id: &str) -> Result<()> {
    let facts = list_facts(db, user_id, 500).await?;
    if facts.len() < OPTIMIZE_MIN_FACTS {
        return Ok(());
    }

    // Build a numbered list so the LLM sees everything.
    let facts_text: String = facts
        .iter()
        .enumerate()
        .map(|(i, f)| format!("{}. [{}] {}", i + 1, f.category, f.fact))
        .collect::<Vec<_>>()
        .join("\n");

    let user_lang = crate::i18n::user_language(db, user_id).await;
    let lang_name = match user_lang.as_str() {
        "de" => "German",
        "en" => "English",
        _ => "German",
    };

    let system_prompt = format!(
        r#"You are a profile-fact optimizer. You will receive a numbered list of facts about a user.

Your job:
1. **Deduplicate**: merge facts that say the same thing.
2. **Correct categories**: assign each fact to exactly one of: personal, preferences, location, work, other.
3. **Consolidate**: if multiple facts can be combined into one clearer statement, do so.  Keep atomic facts atomic — only merge when they genuinely overlap.
4. **Preserve meaning**: never invent information. If two facts conflict, keep the one that sounds more recent or specific.
5. **Language**: write ALL facts in {lang}. This is the user's preferred language. Translate any facts that are in a different language.

Current facts:
{facts}

Respond with a JSON array. Each element must have:
- "category": one of "personal", "preferences", "location", "work", "other"
- "fact": a short, clear statement in {lang}
- "from": the numbers of the facts above that this one was made from, e.g. [3] or [2, 5]

Respond ONLY with the JSON array, nothing else."#,
        facts = facts_text,
        lang = lang_name
    );

    // A helper call: the utility model, or the main model while none is set.
    let provider = crate::llm::usage::utility_provider(
        db,
        creds,
        crate::llm::usage::purpose::PROFILE_DEDUPE,
        Some(user_id),
        None,
    )
    .await?;

    let messages = vec![
        ChatMessage::system(system_prompt),
        ChatMessage::user("Optimize the facts above.".to_string()),
    ];

    let response = provider.chat(&messages, &[], 0.1).await?;

    let text = match response {
        LlmResponse::Text(t) => t,
        _ => return Ok(()),
    };

    // Parse response (handle optional code fences).
    let text = text.trim();
    let json_str = if text.starts_with("```") {
        text.lines()
            .skip(1)
            .take_while(|l| !l.starts_with("```"))
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text.to_string()
    };

    let optimized: Vec<OptimizedFact> = match serde_json::from_str(&json_str) {
        Ok(f) => f,
        Err(e) => {
            warn!("Failed to parse profile optimization response: {e}");
            return Ok(());
        }
    };

    if optimized.is_empty() {
        return Ok(());
    }

    // Only replace if the optimized set is meaningfully smaller or the same
    // size — never let the LLM inflate the fact count — and only when every
    // new fact says which of the old ones it was made from, so that who
    // added a fact is never lost.
    let Some(replacement) = plan_replacement(&facts, &optimized) else {
        warn!(
            user_id = %user_id,
            before = facts.len(),
            after = optimized.len(),
            "Profile optimization returned more facts than it was given, or facts with no origin — skipping"
        );
        return Ok(());
    };

    // Replace: delete old facts and insert optimized ones.
    let mut tx = db.begin().await.context("Failed to begin transaction")?;

    sqlx::query("DELETE FROM user_profile WHERE user_id = ?")
        .bind(user_id)
        .execute(&mut *tx)
        .await
        .context("Failed to clear old profile facts")?;

    for fact in &replacement {
        let id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO user_profile (id, user_id, fact_text, category, source, agent_id) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(user_id)
        .bind(&fact.fact)
        .bind(&fact.category)
        .bind(&fact.source)
        .bind(&fact.agent_id)
        .execute(&mut *tx)
        .await
        .context("Failed to insert optimized fact")?;
    }

    tx.commit()
        .await
        .context("Failed to commit optimized facts")?;

    info!(
        user_id = %user_id,
        before = facts.len(),
        after = replacement.len(),
        "Profile facts optimized"
    );

    Ok(())
}

/// One fact as the optimiser's model returned it.
#[derive(Debug, Deserialize)]
struct OptimizedFact {
    category: String,
    fact: String,
    /// The 1-based numbers of the facts it was made from.
    #[serde(default)]
    from: Vec<usize>,
}

/// A fact about to replace the ones it was made from.
#[derive(Debug, PartialEq, Eq)]
struct ReplacementFact {
    fact: String,
    category: String,
    source: String,
    agent_id: String,
}

/// Who added a fact made from several: the user's own entry outranks what
/// the Selu was told, which outranks what was picked up automatically.
fn source_rank(source: &str) -> u8 {
    match source {
        "manual" => 2,
        "agent" => 1,
        _ => 0,
    }
}

/// What the optimised facts become, each with the `source` and `agent_id` of
/// the facts it was made from. `None` when the result cannot be trusted:
/// more facts than before, or a fact that does not name its origin.
fn plan_replacement(
    facts: &[ProfileFact],
    optimized: &[OptimizedFact],
) -> Option<Vec<ReplacementFact>> {
    const CATEGORIES: [&str; 5] = ["personal", "preferences", "location", "work", "other"];
    if optimized.len() > facts.len() {
        return None;
    }
    let mut replacement = Vec::new();
    for fact in optimized {
        let text = fact.fact.trim();
        if text.is_empty() {
            continue;
        }
        let origin = fact
            .from
            .iter()
            .filter_map(|number| facts.get(number.checked_sub(1)?))
            .max_by_key(|origin| source_rank(&origin.source))
            // A fact returned word for word needs no number.
            .or_else(|| facts.iter().find(|origin| origin.fact.trim() == text))?;
        replacement.push(ReplacementFact {
            fact: text.to_string(),
            category: if CATEGORIES.contains(&fact.category.as_str()) {
                fact.category.clone()
            } else {
                "other".to_string()
            },
            source: origin.source.clone(),
            agent_id: origin.agent_id.clone(),
        });
    }
    (!replacement.is_empty()).then_some(replacement)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fact(text: &str, source: &str) -> ProfileFact {
        ProfileFact {
            id: text.to_string(),
            user_id: "user-1".to_string(),
            fact: text.to_string(),
            category: "other".to_string(),
            source: source.to_string(),
            agent_id: if source == "manual" {
                "system"
            } else {
                "default"
            }
            .to_string(),
            created_at: String::new(),
            updated_at: String::new(),
        }
    }

    fn optimized(text: &str, from: &[usize]) -> OptimizedFact {
        OptimizedFact {
            category: "personal".to_string(),
            fact: text.to_string(),
            from: from.to_vec(),
        }
    }

    #[test]
    fn optimised_facts_keep_who_added_them() {
        let facts = [
            fact("Lives in Berlin", "manual"),
            fact("Likes tea", "auto"),
            fact("Lives in Berlin, Germany", "auto"),
            fact("Works at a school", "agent"),
        ];
        let replacement = plan_replacement(
            &facts,
            &[
                // Merged from the user's own entry and an automatic one.
                optimized("Lives in Berlin, Germany", &[1, 3]),
                optimized("Likes tea", &[2]),
                // No number, but word for word one of the old facts.
                optimized("Works at a school", &[]),
            ],
        )
        .unwrap();
        let sources: Vec<(&str, &str)> = replacement
            .iter()
            .map(|fact| (fact.source.as_str(), fact.agent_id.as_str()))
            .collect();
        assert_eq!(
            sources,
            vec![
                ("manual", "system"),
                ("auto", "default"),
                ("agent", "default")
            ]
        );
    }

    #[test]
    fn an_optimisation_that_loses_where_a_fact_came_from_is_not_applied() {
        let facts = [fact("Lives in Berlin", "manual"), fact("Likes tea", "auto")];
        // A new sentence with no origin, or a number that points nowhere.
        assert!(plan_replacement(&facts, &[optimized("Loves coffee", &[])]).is_none());
        assert!(plan_replacement(&facts, &[optimized("Loves coffee", &[7])]).is_none());
        assert!(plan_replacement(&facts, &[optimized("Loves coffee", &[0])]).is_none());
        // More facts than before.
        assert!(
            plan_replacement(
                &facts,
                &[
                    optimized("Lives in Berlin", &[1]),
                    optimized("Likes tea", &[2]),
                    optimized("Likes tea a lot", &[2]),
                ],
            )
            .is_none()
        );
    }

    async fn test_db() -> SqlitePool {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE user_profile (
                id TEXT PRIMARY KEY,
                user_id TEXT NOT NULL,
                fact_text TEXT NOT NULL,
                category TEXT NOT NULL DEFAULT 'other',
                source TEXT NOT NULL DEFAULT 'manual',
                agent_id TEXT NOT NULL DEFAULT 'system',
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                updated_at TEXT NOT NULL DEFAULT (datetime('now'))
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn update_fact_requires_matching_user() {
        let db = test_db().await;
        let id = add_fact(
            &db,
            "user-1",
            "Lives in Berlin",
            "location",
            "manual",
            "system",
        )
        .await
        .unwrap();

        assert!(
            !update_fact(&db, "user-2", &id, "Lives in Bonn", "location")
                .await
                .unwrap()
        );
        assert!(
            update_fact(&db, "user-1", &id, "Lives in Bonn", "location")
                .await
                .unwrap()
        );
        let facts = list_facts(&db, "user-1", 10).await.unwrap();
        assert_eq!(facts[0].fact, "Lives in Bonn");
    }
}
