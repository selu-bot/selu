//! What a provider can do: the `serves` and `tools` parts of a declaration.
//!
//! `serves` lists verbs of shared concepts (`event.create`) the provider
//! carries out — a skill with one of its tools, a device connector with a
//! command. `tools` lists what a device connector offers outside any
//! concept. Nothing here knows a provider: who serves what is read from
//! what each one declared.

use serde_json::{Map, Value};

use crate::capabilities::manifest::RISK_CLASSES;
use crate::providers::concepts;
use crate::providers::contract::{Declaration, Origin, Problem, codes};
use crate::providers::declared::{self, Tools};
use crate::providers::wording::{self, Variant};

pub const UNKNOWN_VERB: &str = "unknown_verb";
pub const COMMAND_MISSING: &str = "command_missing";

/// How a provider carries out a verb.
#[derive(Debug, Clone, PartialEq)]
pub enum How {
    /// A skill on the server: one of its tools, and how the arguments of
    /// the concept become the tool's.
    Tool { tool: String, args: Value },
    /// A device connector: a command for the queue (`<connector>.<verb>`)
    /// and its risk class.
    Command {
        command: String,
        risk: Option<String>,
    },
}

/// One entry of `serves`.
#[derive(Debug, Clone, PartialEq)]
pub struct Serve {
    pub concept: &'static str,
    pub verb: String,
    pub how: How,
    /// How the provider words it, where it said so.
    pub wording: Vec<Variant>,
}

/// One entry of a device connector's `tools`: a tool outside any concept.
#[derive(Debug, Clone, PartialEq)]
pub struct OwnTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub command: String,
    pub risk: Option<String>,
    /// How the connector words it, where it said so.
    pub wording: Vec<Variant>,
}

fn problem(code: &str, at: &str) -> Problem {
    Problem {
        code: code.to_string(),
        at: at.to_string(),
    }
}

fn text<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn read_risk(entry: &Value, at: &str) -> Result<Option<String>, Problem> {
    match entry.get("risk") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(risk)) if RISK_CLASSES.contains(&risk.trim()) => {
            Ok(Some(risk.trim().to_string()))
        }
        Some(_) => Err(problem(codes::BAD_VALUE, &format!("{at}.risk"))),
    }
}

/// A command a connector declares must be its own: `<connector id>.<verb>`.
fn read_command(entry: &Value, provider: &str, at: &str) -> Result<String, Problem> {
    let command =
        text(entry, "command").ok_or_else(|| problem(COMMAND_MISSING, &format!("{at}.command")))?;
    match command.split_once('.') {
        Some((connector, verb)) if connector == provider && !verb.is_empty() => {
            Ok(command.to_string())
        }
        _ => Err(problem(codes::BAD_VALUE, &format!("{at}.command"))),
    }
}

fn read_serve(
    origin: Origin,
    provider: &str,
    entry: &Value,
    tools: Tools<'_>,
    at: &str,
) -> Result<Serve, Problem> {
    if !entry.is_object() {
        return Err(problem(codes::NOT_AN_OBJECT, at));
    }
    let verb_at = format!("{at}.verb");
    let (concept, verb) = text(entry, "verb")
        .and_then(|verb| verb.split_once('.'))
        .ok_or_else(|| problem(UNKNOWN_VERB, &verb_at))?;
    let concept = concepts::find(concept)
        .filter(|concept| concept.has_verb(verb))
        .ok_or_else(|| problem(UNKNOWN_VERB, &verb_at))?;
    let how = match origin {
        Origin::Device => How::Command {
            command: read_command(entry, provider, at)?,
            risk: read_risk(entry, at)?,
        },
        Origin::Skill | Origin::Core => {
            let tool_at = format!("{at}.tool");
            let tool = text(entry, "tool").ok_or_else(|| problem(codes::TOOL_MISSING, &tool_at))?;
            // Checked against the provider's tools where they are known;
            // read back from the stored copy they are not, and were.
            if let Some(tools) = tools {
                if !tools.iter().any(|known| known.name == tool) {
                    return Err(problem(codes::TOOL_NOT_FOUND, &tool_at));
                }
            }
            let args = entry.get("args").cloned().unwrap_or(Value::Null);
            declared::check_args(&args, &format!("{at}.args"))?;
            How::Tool {
                tool: tool.to_string(),
                args,
            }
        }
    };
    Ok(Serve {
        concept: concept.name,
        verb: verb.to_string(),
        how,
        wording: wording::read(entry, at)?,
    })
}

fn read_own_tool(provider: &str, entry: &Value, at: &str) -> Result<OwnTool, Problem> {
    if !entry.is_object() {
        return Err(problem(codes::NOT_AN_OBJECT, at));
    }
    let name = text(entry, "name")
        .filter(|name| {
            name.len() <= 48
                && name
                    .chars()
                    .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_')
        })
        .ok_or_else(|| problem(codes::BAD_ID, &format!("{at}.name")))?;
    let description = text(entry, "description")
        .ok_or_else(|| problem(codes::BAD_VALUE, &format!("{at}.description")))?;
    let input_schema = match entry.get("input_schema") {
        None | Some(Value::Null) => serde_json::json!({ "type": "object", "properties": {} }),
        Some(schema) if schema.is_object() => schema.clone(),
        Some(_) => return Err(problem(codes::BAD_VALUE, &format!("{at}.input_schema"))),
    };
    Ok(OwnTool {
        name: name.to_string(),
        description: description.chars().take(600).collect(),
        input_schema,
        command: read_command(entry, provider, at)?,
        risk: read_risk(entry, at)?,
        wording: wording::read(entry, at)?,
    })
}

fn entries<'a>(raw: &'a Map<String, Value>, key: &str) -> &'a [Value] {
    raw.get(key)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

fn read_all(
    origin: Origin,
    provider: &str,
    raw: &Map<String, Value>,
    tools: Tools<'_>,
    problems: &mut Vec<Problem>,
) -> (Vec<Serve>, Vec<OwnTool>) {
    let mut serves: Vec<Serve> = Vec::new();
    for (index, entry) in entries(raw, "serves").iter().enumerate() {
        let at = format!("serves[{index}]");
        match read_serve(origin, provider, entry, tools, &at) {
            Ok(serve)
                if serves
                    .iter()
                    .any(|known| known.concept == serve.concept && known.verb == serve.verb) =>
            {
                problems.push(problem(codes::DUPLICATE_ID, &format!("{at}.verb")));
            }
            Ok(serve) => serves.push(serve),
            Err(found) => problems.push(found),
        }
    }
    let mut own: Vec<OwnTool> = Vec::new();
    // A skill's tools are in its manifest; only a connector lists them here.
    if origin == Origin::Device {
        for (index, entry) in entries(raw, "tools").iter().enumerate() {
            let at = format!("tools[{index}]");
            match read_own_tool(provider, entry, &at) {
                Ok(tool) if own.iter().any(|known| known.name == tool.name) => {
                    problems.push(problem(codes::DUPLICATE_ID, &format!("{at}.name")));
                }
                Ok(tool) => own.push(tool),
                Err(found) => problems.push(found),
            }
        }
    }
    (serves, own)
}

/// Check the `serves` and `tools` of a raw declaration. Every entry stands
/// alone: a bad one is reported and left out, its neighbours keep working.
/// Returns whether anything was left out.
pub fn check(
    origin: Origin,
    provider: &str,
    raw: &Map<String, Value>,
    tools: Tools<'_>,
    problems: &mut Vec<Problem>,
) -> bool {
    let before = problems.len();
    read_all(origin, provider, raw, tools, problems);
    problems.len() > before
}

/// What a stored declaration serves. Entries that were reported as
/// problems when it was stored are left out here as well.
pub fn serves(origin: Origin, declaration: &Declaration) -> Vec<Serve> {
    read_all(
        origin,
        &declaration.id,
        &declaration.later,
        None,
        &mut Vec::new(),
    )
    .0
}

/// The tools outside any concept a stored declaration offers.
pub fn own_tools(origin: Origin, declaration: &Declaration) -> Vec<OwnTool> {
    read_all(
        origin,
        &declaration.id,
        &declaration.later,
        None,
        &mut Vec::new(),
    )
    .1
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::contract::{Status, validate, validate_with_tools};
    use crate::providers::declared::ToolInfo;
    use serde_json::json;

    fn connector() -> Value {
        json!({
            "contract": 1, "id": "notes", "label": { "en": "Notes", "de": "Notizen" },
            "context": [],
            "serves": [
                { "verb": "task.create", "command": "notes.create", "risk": "write" },
                { "verb": "task.delete", "command": "notes.delete" },
                { "verb": "task.fly", "command": "notes.fly" },
                { "verb": "task.update", "command": "other.update" },
                { "verb": "task.complete" },
                { "verb": "task.create", "command": "notes.create_again" }
            ],
            "tools": [
                { "name": "pin", "description": "Pin a note to the top.", "command": "notes.pin",
                  "risk": "write", "input_schema": { "type": "object", "properties": { "id": { "type": "string" } } } },
                { "name": "Shout", "description": "x", "command": "notes.shout" },
                { "name": "burn", "description": "Burn it.", "command": "notes.burn", "risk": "fun" }
            ]
        })
    }

    #[test]
    fn a_connector_serves_what_it_declared_well_and_the_rest_is_reported() {
        let validated = validate(Origin::Device, &connector());
        assert_eq!(validated.status, Status::Partial);
        let problems: Vec<(String, String)> = validated
            .problems
            .iter()
            .map(|problem| (problem.code.clone(), problem.at.clone()))
            .collect();
        assert_eq!(
            problems,
            [
                ("unknown_verb", "serves[2].verb"),
                ("bad_value", "serves[3].command"),
                ("command_missing", "serves[4].command"),
                ("duplicate_id", "serves[5].verb"),
                ("bad_id", "tools[1].name"),
                ("bad_value", "tools[2].risk"),
            ]
            .map(|(code, at)| (code.to_string(), at.to_string()))
        );
        let declaration = validated.declaration.unwrap();
        // Read back from the stored copy it is the same.
        let stored: Declaration =
            serde_json::from_str(&serde_json::to_string(&declaration).unwrap()).unwrap();
        let serves = serves(Origin::Device, &stored);
        assert_eq!(
            serves,
            vec![
                Serve {
                    concept: "task",
                    verb: "create".into(),
                    how: How::Command {
                        command: "notes.create".into(),
                        risk: Some("write".into())
                    },
                    wording: Vec::new(),
                },
                Serve {
                    concept: "task",
                    verb: "delete".into(),
                    how: How::Command {
                        command: "notes.delete".into(),
                        risk: None
                    },
                    wording: Vec::new(),
                },
            ]
        );
        let own = own_tools(Origin::Device, &stored);
        assert_eq!(own.len(), 1);
        assert_eq!(own[0].name, "pin");
        assert_eq!(own[0].command, "notes.pin");
    }

    #[test]
    fn a_skill_serves_a_verb_with_one_of_its_tools() {
        let raw = json!({
            "contract": 1, "id": "shelf", "label": { "en": "Shelf", "de": "Regal" },
            "serves": [
                { "verb": "event.create", "tool": "add", "args": { "name": "{{title}}" } },
                { "verb": "event.update", "tool": "missing" },
                { "verb": "event.delete", "tool": "add", "args": { "name": "{{title" } }
            ],
            "tools": [ { "name": "pin", "description": "x", "command": "shelf.pin" } ]
        });
        let tools = [ToolInfo {
            name: "add".into(),
            risk: Some("write".into()),
        }];
        let validated = validate_with_tools(Origin::Skill, &raw, Some(&tools));
        assert_eq!(validated.status, Status::Partial);
        let codes: Vec<&str> = validated
            .problems
            .iter()
            .map(|problem| problem.code.as_str())
            .collect();
        assert_eq!(codes, ["tool_not_found", "bad_path"]);
        let declaration = validated.declaration.unwrap();
        let serves = serves(Origin::Skill, &declaration);
        assert_eq!(
            serves.len(),
            2,
            "the stored copy is not checked against tools again"
        );
        assert_eq!(
            serves[0].how,
            How::Tool {
                tool: "add".into(),
                args: json!({ "name": "{{title}}" })
            }
        );
        // A skill's tools are in its manifest, not here.
        assert!(own_tools(Origin::Skill, &declaration).is_empty());
    }
}
