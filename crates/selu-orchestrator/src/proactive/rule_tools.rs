//! The chat tool `attention_rule_set`: saying what the Selu should and
//! should not speak up about.
//!
//! "Stop telling me about the dishwasher" and "always tell me at once about
//! anything from school" become rules in the user's own words. They apply
//! from the next thing that comes in, and the user finds them under "How I
//! decide", where each can be switched off or removed.
//!
//! Only a chat has this tool. A look the Selu takes on its own reads text
//! other people wrote; nothing in there may pass for the user's word.

use anyhow::Result;
use serde_json::{Value, json};

use crate::llm::provider::ToolSpec;
use crate::llm::tool_loop::ToolDispatchResult;
use crate::proactive::rules::{self, Change, EFFECTS, RuleError, RuleView};
use crate::state::AppState;

pub const ATTENTION_RULE_SET: &str = "attention_rule_set";

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: ATTENTION_RULE_SET.to_string(),
        description: "Write down what the user wants to be told about on your own, and what \
            not. Use it whenever they say so: 'stop telling me about …', 'always tell me \
            about …', 'only in the morning summary', 'more of that', 'less of that'. Give \
            `rule` in the user's own words and language and the `effect`. To change a rule, \
            give its `id` with what should be different; to take one back, give its `id` and \
            `remove`. Call it without arguments to see the rules there are."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "rule": { "type": "string", "description": "What it is about, in the user's words, e.g. 'anything from school' or 'the dishwasher'." },
                "effect": { "type": "string", "enum": EFFECTS, "description": "always_tell: tell at once, every time. never_tell: never bring it up. digest_only: only in briefings. boost: more of this. damp: less of this." },
                "id": { "type": "string", "description": "The id of an existing rule, to change or remove it." },
                "on": { "type": "boolean", "description": "With `id`: false switches the rule off without removing it, true switches it back on." },
                "remove": { "type": "boolean", "description": "With `id`: remove the rule." }
            }
        }),
    }]
}

pub fn is_rule_tool(name: &str) -> bool {
    name == ATTENTION_RULE_SET
}

fn done(value: Value) -> Result<ToolDispatchResult> {
    Ok(ToolDispatchResult::Done(value.to_string()))
}

fn line(rule: &RuleView) -> Value {
    json!({
        "id": rule.id,
        "effect": rule.effect,
        "rule": rule.text,
        "from": match rule.origin.as_str() {
            "stated" => "the user said so",
            "feedback" => "the user said 'less / more like this' on something you told them",
            _ => "you noticed a habit",
        },
        "state": match rule.state.as_str() {
            "active" => "applies",
            "off" => "switched off by the user",
            _ => "you asked the user about it; it does not apply until they say yes",
        },
    })
}

fn why_not(error: RuleError) -> &'static str {
    match error {
        RuleError::Invalid => "give `rule` in the user's words and an `effect` from the list",
        RuleError::TooMany => "there are very many rules already; remove some first",
        RuleError::NotFound => "there is no such rule; call without arguments to see the ids",
    }
}

pub async fn dispatch(
    state: &AppState,
    user_id: &str,
    proactive: bool,
    name: &str,
    args: &Value,
) -> Option<Result<ToolDispatchResult>> {
    if name != ATTENTION_RULE_SET {
        return None;
    }
    if proactive {
        // Not offered there; refused all the same.
        return Some(done(
            json!({ "error": "only the user can say what they want to be told" }),
        ));
    }
    Some(attention_rule_set(state, user_id, args).await)
}

async fn attention_rule_set(
    state: &AppState,
    user_id: &str,
    args: &Value,
) -> Result<ToolDispatchResult> {
    let db = &state.db;
    let text = |key: &str| {
        args.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let (id, rule, effect) = (text("id"), text("rule"), text("effect"));
    let Some(id) = id else {
        let (Some(rule), Some(effect)) = (rule, effect) else {
            let rules = rules::list(db, user_id).await?;
            return done(json!({
                "rules": rules.iter().map(line).collect::<Vec<_>>(),
                "note": if rules.is_empty() { "there are no rules yet; call again with `rule` and `effect`" } else { "the user sees these under 'How I decide'" },
            }));
        };
        return match rules::state_rule(db, user_id, effect, rule).await? {
            Ok(stated) => done(json!({
                "written_down": line(&stated),
                "note": "It applies from the next thing that comes in. The user finds it under 'How I decide'.",
            })),
            Err(error) => done(json!({ "error": why_not(error) })),
        };
    };
    if args.get("remove").and_then(Value::as_bool) == Some(true) {
        return if rules::remove(db, user_id, id).await? {
            done(json!({ "removed": id }))
        } else {
            done(json!({ "error": why_not(RuleError::NotFound) }))
        };
    }
    let change = Change {
        on: args.get("on").and_then(Value::as_bool),
        effect,
        text: rule,
    };
    match rules::change(db, user_id, id, &change).await? {
        Ok(changed) => done(json!({ "changed": line(&changed) })),
        Err(error) => done(json!({ "error": why_not(error) })),
    }
}
