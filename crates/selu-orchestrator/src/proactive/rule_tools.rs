//! The chat tool `attention_rule_set`: saying what the Selu should and
//! should not speak up about.
//!
//! "Stop telling me about the dishwasher" and "always tell me at once about
//! anything from school" become rules in the user's own words. They apply
//! from the next thing that comes in, and the user finds them under "How I
//! decide", where each can be switched off or removed.
//!
//! A rule to always or never tell is a promise, so it has to say what it
//! matches (`proactive::matching`): then the rule tier decides and no
//! model's opinion is asked. What cannot be said as a match is not written
//! down as if it were settled: the tool answers that it cannot be kept, and
//! the Selu tells the user so. Only when the user still wants it kept as a
//! wish is it stored in words alone.
//!
//! Only a chat has this tool. A look the Selu takes on its own reads text
//! other people wrote; nothing in there may pass for the user's word.

use anyhow::Result;
use serde_json::{Value, json};

use crate::llm::provider::ToolSpec;
use crate::llm::tool_loop::ToolDispatchResult;
use crate::proactive::matching;
use crate::proactive::rules::{self, Change, EFFECTS, RuleError, RuleView};
use crate::state::AppState;

pub const ATTENTION_RULE_SET: &str = "attention_rule_set";

pub fn tool_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: ATTENTION_RULE_SET.to_string(),
        description: "Write down what the user wants to be told about on your own, and what \
            not. Use it whenever they say so: 'tell me every time …', 'stop telling me about …', \
            'always tell me about …', 'only in the morning summary', 'more of that', 'less of \
            that'. Give `rule` in the user's own words and language and the `effect`. \
            always_tell and never_tell are promises: they also need `match`, which says what \
            the rule applies to, so that it holds every time without anyone's judgement. Call \
            with `lookup: true` first to see what can be matched. If what the user wants is not \
            there, do not pretend: tell them you cannot promise it and what you could do \
            instead. After writing a rule down, confirm it to the user in one sentence that \
            says what you will do, including what happens during their quiet hours. To change \
            a rule, give its `id` with what should be different; to take one back, give its \
            `id` and `remove`. Call it without arguments to see the rules there are."
            .to_string(),
        parameters: json!({
            "type": "object",
            "properties": {
                "rule": { "type": "string", "description": "What it is about, in the user's words, e.g. 'anything from school' or 'the dishwasher'." },
                "effect": { "type": "string", "enum": EFFECTS, "description": "always_tell: tell at once, every time. never_tell: never bring it up. digest_only: only in briefings. boost: more of this. damp: less of this." },
                "lookup": { "type": "boolean", "description": "True: see what a rule can match — the kinds of thing that can happen, the fields of a kind a value can be asked of (such as the name of a place), the people and the watched things. Nothing is written down." },
                "match": {
                    "type": "object",
                    "description": "What the rule applies to, built from `lookup`. Needed for always_tell and never_tell.",
                    "properties": {
                        "kinds": { "type": "array", "items": { "type": "string" }, "description": "One or more `kind` values from `lookup`, e.g. arriving at and leaving a place are two kinds." },
                        "where": { "type": "object", "description": "Field → value, for fields the kinds offer under `where`, e.g. {\"place\": \"Home\"}. Every kind given must offer the field." },
                        "person": { "type": "string", "description": "Only when it names this person: an id or exact name from `lookup`." },
                        "watch": { "type": "string", "description": "Only from this watched thing: an id or exact name from `lookup`." }
                    },
                    "required": ["kinds"]
                },
                "each_time": { "type": "boolean", "description": "With always_tell: true when the user wants to hear of every single time ('every time', 'whenever', 'each'). Then nothing is folded into what was said earlier that day." },
                "even_in_quiet_hours": { "type": "boolean", "description": "With always_tell: true only when the user said so ('even at night', 'always, whatever the time'). Otherwise what happens in their quiet hours or while their phone says not to disturb waits and is in the morning summary." },
                "words_only": { "type": "boolean", "description": "With always_tell or never_tell and no `match`: true only after you told the user that this cannot be promised and they still want it kept as a wish." },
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
        "kept": match &rule.matches {
            Some(found) => found.summary.clone(),
            None => "words only: read when things come in, not a promise".to_string(),
        },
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

/// What the Selu is told when it tries to write down a promise in words
/// alone.
const CANNOT_BE_KEPT: &str = "Not written down. A rule to always or never tell is a promise, and \
    words alone cannot be kept: nothing would decide when they apply. Call with `lookup: true` \
    and give `match` built from what is listed there. If what the user wants is not there, tell \
    them plainly that you cannot promise it, and offer what you can do instead (something that \
    is listed, or a look at a time they choose). Only if they then still want it kept as a wish, \
    call again with `words_only: true`.";

fn why_not(error: RuleError) -> &'static str {
    match error {
        RuleError::Invalid => "give `rule` in the user's words and an `effect` from the list",
        RuleError::TooMany => "there are very many rules already; remove some first",
        RuleError::NotFound => "there is no such rule; call without arguments to see the ids",
        RuleError::HasMatch => {
            "this rule says what it matches, so only `on` can be changed; to change anything \
             else remove it and write it down anew"
        }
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
    let flag = |key: &str| args.get(key).and_then(Value::as_bool) == Some(true);
    let (id, rule, effect) = (text("id"), text("rule"), text("effect"));
    let language = crate::i18n::user_language(db, user_id).await;
    if flag("lookup") {
        return done(matching::what_can_be_matched(db, user_id, &language).await?);
    }
    let Some(id) = id else {
        let (Some(rule), Some(effect)) = (rule, effect) else {
            let rules = rules::list(db, user_id).await?;
            return done(json!({
                "rules": rules.iter().map(line).collect::<Vec<_>>(),
                "note": if rules.is_empty() { "there are no rules yet; call again with `rule` and `effect`" } else { "the user sees these under 'How I decide'" },
            }));
        };
        let promise = matches!(effect, "always_tell" | "never_tell");
        let stated = match args.get("match").filter(|given| given.is_object()) {
            Some(given) => {
                let stating = rules::Stating {
                    effect,
                    text: Some(rule),
                    given,
                    each_time: flag("each_time"),
                    even_in_quiet_hours: flag("even_in_quiet_hours"),
                };
                match rules::state_matching(db, user_id, &language, &stating).await? {
                    Ok(stated) => Ok(stated),
                    Err(rules::NotKept::Match(problem)) => {
                        return done(json!({ "error": problem, "written_down": false }));
                    }
                    Err(rules::NotKept::Rule(error)) => Err(error),
                }
            }
            None if promise && !flag("words_only") => {
                return done(json!({
                    "error": CANNOT_BE_KEPT,
                    "written_down": false,
                }));
            }
            None => rules::state_rule(db, user_id, effect, rule, None).await?,
        };
        return match stated {
            Ok(stated) => match &stated.matches {
                Some(kept) => done(json!({
                    "written_down": line(&stated),
                    "it_will": kept.summary,
                    "note": "This holds from the next thing that comes in, every time, whatever \
                             else is going on. Confirm it to the user now in one sentence in their \
                             language that says what you will do, including what `it_will` says \
                             about quiet hours. They find it under 'How I decide'.",
                })),
                None if promise => done(json!({
                    "written_down": line(&stated),
                    "note": "Kept as a wish in words only. It is read when things come in, but \
                             nothing guarantees it. Say exactly that to the user; do not confirm \
                             it as settled. They find it under 'How I decide'.",
                })),
                None => done(json!({
                    "written_down": line(&stated),
                    "note": "It applies from the next thing that comes in. The user finds it under 'How I decide'.",
                })),
            },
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
