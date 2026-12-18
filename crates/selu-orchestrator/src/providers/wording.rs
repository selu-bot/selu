//! How an action reads: before it happens and once it has.
//!
//! "Switch on the hall light" is what the user is asked, what a
//! notification offers and what is said when it did not work. "Switched on
//! the hall light" is what the record says afterwards. The two are
//! different sentences, so each is written out — one is never made from
//! the other by putting a word in front.
//!
//! Who words an action is whoever carries it out: an entry of `serves` or
//! `tools` may carry `wording`, a list tried in order:
//!
//! ```json
//! "wording": [
//!   { "when": { "pinned": true },
//!     "do":   { "en": "Pin {{title}} to the top", "de": "{{title}} oben anheften" },
//!     "done": { "en": "Pinned {{title}} to the top", "de": "{{title}} oben angeheftet" } },
//!   { "do":   { "en": "Change {{title}}", "de": "{{title}} ändern" },
//!     "done": { "en": "Changed {{title}}", "de": "{{title}} geändert" } }
//! ]
//! ```
//!
//! An entry applies when every argument named under `when` has that value
//! and every placeholder it uses has something behind it. Placeholders read
//! the call's arguments; `{{title}}` is the item's own name (or what a new
//! one is to be called). Where a provider declares nothing, a verb of a
//! shared concept reads the way the concept words it below, and anything
//! else is said in a sentence that names only the provider.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde_json::{Map, Value, json};

use crate::providers::contract::{Label, Problem, codes};
use crate::providers::paths::{Path, Template};

const MAX_VARIANTS: usize = 24;
const MAX_TEMPLATE_CHARS: usize = 200;
const MAX_VALUE_CHARS: usize = 120;

/// An action in both forms, in the user's language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wording {
    /// What is to be done: "Switch on the hall light".
    pub doing: String,
    /// What was done: "Switched on the hall light".
    pub done: String,
}

/// One way to say an action, in both languages.
#[derive(Debug, Clone, PartialEq)]
struct Phrase {
    en: Template,
    de: Template,
}

impl Phrase {
    fn filled(&self, german: bool, scope: &Value) -> Option<String> {
        let template = if german { &self.de } else { &self.en };
        template.filled(scope).filter(|text| !text.is_empty())
    }
}

/// One entry of `wording`.
#[derive(Debug, Clone, PartialEq)]
pub struct Variant {
    when: Vec<(Path, Value)>,
    doing: Phrase,
    done: Phrase,
}

impl Variant {
    fn applies(&self, scope: &Value) -> bool {
        self.when
            .iter()
            .all(|(path, wanted)| path.first(scope).is_some_and(|found| same(found, wanted)))
    }
}

/// Whether two declared values are the same; numbers by what they are worth.
fn same(found: &Value, wanted: &Value) -> bool {
    match (found.as_f64(), wanted.as_f64()) {
        (Some(found), Some(wanted)) => found == wanted,
        _ => found == wanted,
    }
}

fn problem(code: &str, at: &str) -> Problem {
    Problem {
        code: code.to_string(),
        at: at.to_string(),
    }
}

fn read_phrase(value: Option<&Value>, at: &str) -> Result<Phrase, Problem> {
    let text = |language: &str| {
        value
            .and_then(|value| value.get(language))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.chars().count() <= MAX_TEMPLATE_CHARS)
            .ok_or_else(|| problem(codes::LABEL_MISSING_LANGUAGE, at))
    };
    let parse = |raw: &str| Template::parse(raw).map_err(|_| problem(codes::BAD_PATH, at));
    Ok(Phrase {
        en: parse(text("en")?)?,
        de: parse(text("de")?)?,
    })
}

fn read_variant(entry: &Value, at: &str) -> Result<Variant, Problem> {
    let Some(object) = entry.as_object() else {
        return Err(problem(codes::NOT_AN_OBJECT, at));
    };
    let mut when = Vec::new();
    match object.get("when") {
        None | Some(Value::Null) => {}
        Some(Value::Object(conditions)) => {
            for (key, wanted) in conditions {
                let at = format!("{at}.when.{key}");
                if wanted.is_object() || wanted.is_array() || wanted.is_null() {
                    return Err(problem(codes::BAD_VALUE, &at));
                }
                let path = Path::parse_relative(key).map_err(|_| problem(codes::BAD_PATH, &at))?;
                when.push((path, wanted.clone()));
            }
        }
        Some(_) => return Err(problem(codes::BAD_VALUE, &format!("{at}.when"))),
    }
    Ok(Variant {
        when,
        doing: read_phrase(object.get("do"), &format!("{at}.do"))?,
        done: read_phrase(object.get("done"), &format!("{at}.done"))?,
    })
}

/// Read the `wording` of one declared entry. Nothing declared is fine: the
/// entry is worded by its concept, or neutrally.
pub fn read(entry: &Value, at: &str) -> Result<Vec<Variant>, Problem> {
    let at = format!("{at}.wording");
    match entry.get("wording") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(one @ Value::Object(_)) => Ok(vec![read_variant(one, &at)?]),
        Some(Value::Array(entries)) if entries.len() <= MAX_VARIANTS => entries
            .iter()
            .enumerate()
            .map(|(index, entry)| read_variant(entry, &format!("{at}[{index}]")))
            .collect(),
        Some(_) => Err(problem(codes::BAD_VALUE, &at)),
    }
}

/// How the shared concepts word their own verbs, for a provider that
/// serves one and says nothing more. Written in the form providers use.
static CONCEPT_WORDING: LazyLock<HashMap<(&'static str, &'static str), Vec<Variant>>> =
    LazyLock::new(|| {
        let phrases = |entries: &[[&str; 4]]| -> Vec<Variant> {
            entries
                .iter()
                .map(|[do_en, do_de, done_en, done_de]| {
                    read_variant(
                        &json!({
                            "do": { "en": do_en, "de": do_de },
                            "done": { "en": done_en, "de": done_de },
                        }),
                        "concept",
                    )
                    .expect("core's own wording is well formed")
                })
                .collect()
        };
        HashMap::from([
            (
                ("event", "create"),
                phrases(&[[
                    "Add “{{title}}” to your calendar",
                    "„{{title}}“ in deinen Kalender eintragen",
                    "Added “{{title}}” to your calendar",
                    "„{{title}}“ in deinen Kalender eingetragen",
                ]]),
            ),
            (
                ("event", "update"),
                phrases(&[[
                    "Change “{{title}}” in your calendar",
                    "„{{title}}“ im Kalender ändern",
                    "Changed “{{title}}” in your calendar",
                    "„{{title}}“ im Kalender geändert",
                ]]),
            ),
            (
                ("event", "delete"),
                phrases(&[[
                    "Remove “{{title}}” from your calendar",
                    "„{{title}}“ aus dem Kalender löschen",
                    "Removed “{{title}}” from your calendar",
                    "„{{title}}“ aus dem Kalender gelöscht",
                ]]),
            ),
            (
                ("task", "create"),
                phrases(&[[
                    "Add the reminder “{{title}}”",
                    "Erinnerung „{{title}}“ anlegen",
                    "Added the reminder “{{title}}”",
                    "Erinnerung „{{title}}“ angelegt",
                ]]),
            ),
            (
                ("task", "complete"),
                phrases(&[[
                    "Tick off “{{title}}”",
                    "„{{title}}“ abhaken",
                    "Ticked off “{{title}}”",
                    "„{{title}}“ abgehakt",
                ]]),
            ),
            (
                ("task", "update"),
                phrases(&[[
                    "Change the reminder “{{title}}”",
                    "Erinnerung „{{title}}“ ändern",
                    "Changed the reminder “{{title}}”",
                    "Erinnerung „{{title}}“ geändert",
                ]]),
            ),
            (
                ("task", "delete"),
                phrases(&[[
                    "Remove the reminder “{{title}}”",
                    "Erinnerung „{{title}}“ löschen",
                    "Removed the reminder “{{title}}”",
                    "Erinnerung „{{title}}“ gelöscht",
                ]]),
            ),
            (
                ("person", "contact_details"),
                phrases(&[[
                    "Look up contact details for {{title}}",
                    "Kontaktdaten von {{title}} nachschlagen",
                    "Looked up contact details for {{title}}",
                    "Kontaktdaten von {{title}} nachgeschlagen",
                ]]),
            ),
            (
                ("thing", "set"),
                phrases(&[[
                    "Switch {{title}}",
                    "{{title}} schalten",
                    "Switched {{title}}",
                    "{{title}} geschaltet",
                ]]),
            ),
            (
                ("thing", "run_scene"),
                phrases(&[[
                    "Start the scene “{{title}}”",
                    "Szene „{{title}}“ starten",
                    "Started the scene “{{title}}”",
                    "Szene „{{title}}“ gestartet",
                ]]),
            ),
            (
                ("media", "play"),
                phrases(&[
                    [
                        "Play “{{title}}”",
                        "„{{title}}“ abspielen",
                        "Played “{{title}}”",
                        "„{{title}}“ abgespielt",
                    ],
                    [
                        "Play music",
                        "Musik abspielen",
                        "Started the music",
                        "Musik gestartet",
                    ],
                ]),
            ),
            (
                ("media", "pause"),
                phrases(&[[
                    "Pause the music",
                    "Musik anhalten",
                    "Paused the music",
                    "Musik angehalten",
                ]]),
            ),
            (
                ("media", "queue"),
                phrases(&[[
                    "Play “{{title}}” next",
                    "„{{title}}“ als Nächstes spielen",
                    "Queued “{{title}}” to play next",
                    "„{{title}}“ als Nächstes eingereiht",
                ]]),
            ),
        ])
    });

/// What the placeholders read: the call's arguments as plain values, and
/// `title`. Text is cut to a line's worth, whole numbers lose their ".0",
/// and nothing kept for core's own use (`_…`) is in it.
fn scope(args: &Value, title: &str) -> Value {
    fn plain(value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(
                text.split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(MAX_VALUE_CHARS)
                    .collect(),
            ),
            Value::Number(number) => match number.as_f64() {
                Some(float) if number.is_f64() && float.fract() == 0.0 && float.abs() < 1e15 => {
                    json!(float as i64)
                }
                _ => value.clone(),
            },
            Value::Object(object) => Value::Object(
                object
                    .iter()
                    .map(|(key, value)| (key.clone(), plain(value)))
                    .collect(),
            ),
            Value::Array(entries) => Value::Array(entries.iter().map(plain).collect()),
            other => other.clone(),
        }
    }
    let mut scope: Map<String, Value> = match plain(args) {
        Value::Object(object) => object
            .into_iter()
            .filter(|(key, _)| !key.starts_with('_'))
            .collect(),
        _ => Map::new(),
    };
    let title = plain(&json!(title));
    if title.as_str().is_some_and(|title| !title.is_empty()) {
        scope.insert("title".into(), title);
    } else {
        scope.remove("title");
    }
    Value::Object(scope)
}

/// The first entry that applies, said in the user's language.
fn say(variants: &[Variant], german: bool, scope: &Value) -> Option<Wording> {
    variants
        .iter()
        .filter(|variant| variant.applies(scope))
        .find_map(|variant| {
            Some(Wording {
                doing: variant.doing.filled(german, scope)?,
                done: variant.done.filled(german, scope)?,
            })
        })
}

/// What is said of something nobody worded: that the provider was used,
/// and for what when the call has a name for it.
fn neutral(provider: &Label, german: bool, scope: &Value) -> Wording {
    let label = provider.for_language(if german { "de" } else { "en" });
    let title = scope.get("title").and_then(Value::as_str);
    let (doing, done) = if german {
        (format!("{label} nutzen"), format!("{label} genutzt"))
    } else {
        (format!("Use {label}"), format!("Used {label}"))
    };
    match title {
        Some(title) => Wording {
            doing: format!("{doing}: {title}"),
            done: format!("{done}: {title}"),
        },
        None => Wording { doing, done },
    }
}

/// How a call reads. `declared` is what the provider that carries it out
/// said about it, `verb` the concept and its verb when the call is a verb
/// of a shared concept, `title` the name of what it is about.
pub fn of(
    language: &str,
    declared: &[Variant],
    verb: Option<(&str, &str)>,
    provider: &Label,
    args: &Value,
    title: &str,
) -> Wording {
    let german = language.starts_with("de");
    let scope = scope(args, title);
    say(declared, german, &scope)
        .or_else(|| {
            let concept = CONCEPT_WORDING.get(&verb?)?;
            say(concept, german, &scope)
        })
        .unwrap_or_else(|| neutral(provider, german, &scope))
}

/// What is said once a skill's tool has run and its skill worded only the
/// question: the tool's own name, ticked off.
pub fn ticked_off(language: &str, label: &str) -> String {
    if language.starts_with("de") {
        format!("{label} – erledigt")
    } else {
        format!("{label} – done")
    }
}

/// Fill a sentence a skill wrote for one of its tools from the call's
/// arguments. `None` when it is not a sentence, or a placeholder in it has
/// nothing behind it.
pub fn fill(template: &str, args: &Value) -> Option<String> {
    let template = template.trim();
    if template.chars().count() > MAX_TEMPLATE_CHARS {
        return None;
    }
    Template::parse(template)
        .ok()?
        .filled(&scope(args, ""))
        .filter(|text| !text.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::concepts;

    fn label() -> Label {
        Label {
            en: "Home".into(),
            de: "Zuhause".into(),
        }
    }

    fn home() -> Vec<Variant> {
        read(
            &json!({ "wording": [
                { "when": { "state.on": true },
                  "do": { "en": "Switch on {{title}}", "de": "{{title}} einschalten" },
                  "done": { "en": "Switched on {{title}}", "de": "{{title}} eingeschaltet" } },
                { "when": { "state.on": false },
                  "do": { "en": "Switch off {{title}}", "de": "{{title}} ausschalten" },
                  "done": { "en": "Switched off {{title}}", "de": "{{title}} ausgeschaltet" } },
                { "do": { "en": "Set {{title}} to {{state.brightness}} %", "de": "{{title}} auf {{state.brightness}} % stellen" },
                  "done": { "en": "Set {{title}} to {{state.brightness}} %", "de": "{{title}} auf {{state.brightness}} % gestellt" } }
            ] }),
            "serves[0]",
        )
        .unwrap()
    }

    #[test]
    fn what_a_provider_declared_says_what_actually_happened() {
        let variants = home();
        let said = |language: &str, args: Value| {
            of(
                language,
                &variants,
                Some(("thing", "set")),
                &label(),
                &args,
                "Nanoleaf",
            )
        };
        assert_eq!(
            said("de", json!({ "id": "1", "state": { "on": true } })),
            Wording {
                doing: "Nanoleaf einschalten".into(),
                done: "Nanoleaf eingeschaltet".into()
            }
        );
        assert_eq!(
            said("en", json!({ "state": { "on": false } })).done,
            "Switched off Nanoleaf"
        );
        // A whole number reads as one.
        assert_eq!(
            said("de", json!({ "state": { "brightness": 40.0 } })).done,
            "Nanoleaf auf 40 % gestellt"
        );
        // Nothing declared fits: the concept's own words.
        assert_eq!(
            said("de", json!({ "state": { "locked": true } })),
            Wording {
                doing: "Nanoleaf schalten".into(),
                done: "Nanoleaf geschaltet".into()
            }
        );
    }

    #[test]
    fn every_verb_that_changes_something_has_words_in_both_languages() {
        for concept in ["event", "task", "person", "thing", "media"] {
            let concept = concepts::find(concept).unwrap();
            for verb in concept.verbs {
                if ["find", "list", "now_playing"].contains(verb) {
                    continue;
                }
                let name = (concept.name, *verb);
                for language in ["en", "de"] {
                    let said = of(language, &[], Some(name), &label(), &json!({}), "Milk");
                    let unworded = neutral(&label(), language == "de", &scope(&json!({}), "Milk"));
                    assert_ne!(said, unworded, "{name:?} has no words of its own");
                    assert_ne!(said.doing, said.done, "{name:?}");
                    for text in [&said.doing, &said.done] {
                        assert!(!text.contains(':'), "{name:?}: {text}");
                        assert!(!text.contains("{{"), "{name:?}: {text}");
                    }
                }
            }
        }
        assert_eq!(
            of(
                "de",
                &[],
                Some(("task", "create")),
                &label(),
                &json!({}),
                "Geschenk Sarah"
            )
            .done,
            "Erinnerung „Geschenk Sarah“ angelegt"
        );
        assert_eq!(
            of(
                "en",
                &[],
                Some(("thing", "run_scene")),
                &label(),
                &json!({ "name": "Evening" }),
                "Evening"
            )
            .done,
            "Started the scene “Evening”"
        );
        // Music with nothing named still reads as a sentence.
        assert_eq!(
            of("de", &[], Some(("media", "play")), &label(), &json!({}), "").done,
            "Musik gestartet"
        );
    }

    #[test]
    fn what_nobody_worded_names_the_provider_and_nothing_more() {
        let notes = Label {
            en: "Notes".into(),
            de: "Notizen".into(),
        };
        assert_eq!(
            of("de", &[], None, &notes, &json!({ "id": "7" }), ""),
            Wording {
                doing: "Notizen nutzen".into(),
                done: "Notizen genutzt".into()
            }
        );
        assert_eq!(
            of("en", &[], None, &notes, &json!({}), "Milk").done,
            "Used Notes: Milk"
        );
        // A verb whose words need a name that is not there.
        assert_eq!(
            of("en", &[], Some(("task", "create")), &notes, &json!({}), " ").done,
            "Used Notes"
        );
        assert_eq!(
            ticked_off("de", "Wetter abrufen"),
            "Wetter abrufen – erledigt"
        );
    }

    #[test]
    fn bad_wording_is_reported_where_it_stands() {
        let at = |entry: Value| read(&entry, "tools[2]").unwrap_err();
        let phrase = json!({ "en": "A", "de": "A" });
        assert_eq!(
            at(json!({ "wording": [{ "do": phrase, "done": { "en": "Only English" } }] })),
            problem(codes::LABEL_MISSING_LANGUAGE, "tools[2].wording[0].done")
        );
        assert_eq!(
            at(json!({ "wording": { "do": { "en": "{{a", "de": "A" }, "done": phrase } })),
            problem(codes::BAD_PATH, "tools[2].wording.do")
        );
        assert_eq!(
            at(
                json!({ "wording": [{ "when": { "state": { "on": true } }, "do": phrase, "done": phrase }] })
            ),
            problem(codes::BAD_VALUE, "tools[2].wording[0].when.state")
        );
        assert_eq!(
            at(json!({ "wording": "Switched" })),
            problem(codes::BAD_VALUE, "tools[2].wording")
        );
        assert!(read(&json!({}), "tools[0]").unwrap().is_empty());
        // What core keeps for itself is not for a sentence.
        let own = read(
            &json!({ "wording": { "do": { "en": "{{_command}}", "de": "x" }, "done": phrase } }),
            "t",
        )
        .unwrap();
        assert_eq!(
            of(
                "en",
                &own,
                None,
                &label(),
                &json!({ "_command": "secret" }),
                ""
            )
            .doing,
            "Use Home"
        );
    }
}
