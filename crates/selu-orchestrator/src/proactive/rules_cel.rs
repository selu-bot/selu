//! CEL (Common Expression Language) filters for the rule tier.
//!
//! A rule the user stated ("tell me about any debit over 500") may carry a
//! filter: a CEL expression over the signal's envelope and payload that must
//! evaluate to `true` for the rule to apply. Filters are data the Selu writes;
//! they work for any provider because they only ever see the envelope.
//!
//! Variables available in every filter:
//!   `kind`      — string, the signal's kind
//!   `provider`  — string, the provider id
//!   `title`     — string, the signal's one-line title
//!   `payload`   — map, the item as the provider gave it
//!
//! Examples:
//!   `payload.amount > 500`
//!   `kind.endsWith(".booking") && payload.amount > 500`
use anyhow::{Result, anyhow};
use cel_interpreter::{Context, Program, Value};
use std::collections::HashMap;
use std::sync::Arc;

/// What a filter can look at.
#[derive(Debug, Clone, Copy)]
pub struct CelSignal<'a> {
    pub kind: &'a str,
    pub provider: &'a str,
    pub title: &'a str,
    pub payload: &'a serde_json::Value,
}

/// Returns `true` if the signal passes the CEL `expression`. A filter that
/// does not compile, fails (a field the payload does not have) or does not
/// return a boolean is an error; callers treat that as "does not apply".
pub fn matches(expression: &str, signal: &CelSignal<'_>) -> Result<bool> {
    let program = Program::compile(expression)
        .map_err(|e| anyhow!("CEL compile error in filter {:?}: {}", expression, e))?;

    let mut context = Context::default();
    for (name, value) in [
        ("kind", signal.kind),
        ("provider", signal.provider),
        ("title", signal.title),
    ] {
        context
            .add_variable(name, Value::String(Arc::new(value.to_string())))
            .map_err(|e| anyhow!("CEL context error: {}", e))?;
    }
    context
        .add_variable("payload", json_to_cel(signal.payload))
        .map_err(|e| anyhow!("CEL context error: {}", e))?;

    let result = program
        .execute(&context)
        .map_err(|e| anyhow!("CEL execution error: {}", e))?;

    match result {
        Value::Bool(b) => Ok(b),
        other => Err(anyhow!("CEL filter must return bool, got {:?}", other)),
    }
}

/// Recursively convert a `serde_json::Value` to a `cel_interpreter::Value`.
fn json_to_cel(v: &serde_json::Value) -> Value {
    match v {
        serde_json::Value::Null => Value::Null,
        serde_json::Value::Bool(b) => Value::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Value::Int(i)
            } else {
                Value::Float(n.as_f64().unwrap_or(0.0))
            }
        }
        serde_json::Value::String(s) => Value::String(Arc::new(s.clone())),
        serde_json::Value::Array(arr) => {
            Value::List(Arc::new(arr.iter().map(json_to_cel).collect()))
        }
        serde_json::Value::Object(obj) => {
            let map: HashMap<cel_interpreter::objects::Key, Value> = obj
                .iter()
                .map(|(k, v)| {
                    (
                        cel_interpreter::objects::Key::String(Arc::new(k.clone())),
                        json_to_cel(v),
                    )
                })
                .collect();
            Value::Map(cel_interpreter::objects::Map { map: Arc::new(map) })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn signal<'a>(kind: &'a str, payload: &'a serde_json::Value) -> CelSignal<'a> {
        CelSignal {
            kind,
            provider: "skill:ledger",
            title: "Card payment",
            payload,
        }
    }

    #[test]
    fn a_filter_reads_the_envelope_and_the_payload() {
        let payload = json!({ "amount": 730, "booked": true });
        let booking = signal("skill:ledger.booking", &payload);
        assert!(matches("payload.amount > 500", &booking).unwrap());
        assert!(!matches("payload.amount > 1000", &booking).unwrap());
        assert!(matches("payload.booked", &booking).unwrap());
        assert!(
            matches(
                r#"kind.endsWith(".booking") && payload.amount > 500"#,
                &booking
            )
            .unwrap()
        );
        assert!(matches(r#"provider == "skill:ledger""#, &booking).unwrap());
        assert!(!matches(r#"title.contains("Refund")"#, &booking).unwrap());
    }

    #[test]
    fn a_broken_filter_is_an_error_not_a_match() {
        let payload = json!({});
        let empty = signal("x", &payload);
        assert!(matches("42", &empty).is_err());
        assert!(matches("payload.amount > 500", &empty).is_err());
        assert!(matches("this is not cel (", &empty).is_err());
    }
}
