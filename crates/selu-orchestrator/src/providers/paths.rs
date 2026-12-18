//! Paths and templates — the whole expression language of a declaration.
//!
//! `$.a.b` and `$.a[*].b` read from one item; `{{a.b}}` fills a string from
//! it. There are no conditions and no expressions: anything that needs
//! thinking is computed by the provider and returned as a plain field.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Key(String),
    Index(usize),
    Each,
}

/// A parsed `$.a[*].b` path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path(Vec<Segment>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BadPath;

const MAX_SEGMENTS: usize = 16;

fn is_key_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_' || ch == '-'
}

impl Path {
    pub fn parse(raw: &str) -> Result<Self, BadPath> {
        let raw = raw.trim();
        let rest = raw.strip_prefix('$').ok_or(BadPath)?;
        Self::parse_segments(rest)
    }

    /// Parse the inside of a `{{…}}` placeholder: `a.b` reads like `$.a.b`.
    pub fn parse_relative(raw: &str) -> Result<Self, BadPath> {
        let raw = raw.trim();
        if raw.is_empty() {
            return Err(BadPath);
        }
        if let Some(rest) = raw.strip_prefix('$') {
            return Self::parse_segments(rest);
        }
        Self::parse_segments(&format!(".{raw}"))
    }

    fn parse_segments(mut rest: &str) -> Result<Self, BadPath> {
        let mut segments = Vec::new();
        while !rest.is_empty() {
            if let Some(after) = rest.strip_prefix('.') {
                let end = after
                    .find(|ch: char| !is_key_char(ch))
                    .unwrap_or(after.len());
                if end == 0 {
                    return Err(BadPath);
                }
                segments.push(Segment::Key(after[..end].to_string()));
                rest = &after[end..];
            } else if let Some(after) = rest.strip_prefix('[') {
                let end = after.find(']').ok_or(BadPath)?;
                let inner = after[..end].trim();
                if inner == "*" {
                    segments.push(Segment::Each);
                } else {
                    segments.push(Segment::Index(inner.parse().map_err(|_| BadPath)?));
                }
                rest = &after[end + 1..];
            } else {
                return Err(BadPath);
            }
            if segments.len() > MAX_SEGMENTS {
                return Err(BadPath);
            }
        }
        Ok(Self(segments))
    }

    /// Every value the path reaches. A path without `[*]` reaches at most one.
    pub fn all<'a>(&self, item: &'a Value) -> Vec<&'a Value> {
        let mut current = vec![item];
        for segment in &self.0 {
            let mut next = Vec::new();
            for value in current {
                match segment {
                    Segment::Key(key) => {
                        if let Some(found) = value.get(key.as_str()) {
                            next.push(found);
                        }
                    }
                    Segment::Index(index) => {
                        if let Some(found) = value.get(*index) {
                            next.push(found);
                        }
                    }
                    Segment::Each => {
                        if let Some(items) = value.as_array() {
                            next.extend(items.iter());
                        }
                    }
                }
            }
            current = next;
        }
        current
            .into_iter()
            .filter(|value| !value.is_null())
            .collect()
    }

    pub fn first<'a>(&self, item: &'a Value) -> Option<&'a Value> {
        self.all(item).into_iter().next()
    }
}

/// Plain text of a scalar; `None` for objects, arrays and null.
pub fn scalar_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.trim().to_string()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Text(String),
    Slot(Path),
}

/// A string with `{{a.b}}` placeholders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template(Vec<Piece>);

impl Template {
    pub fn parse(raw: &str) -> Result<Self, BadPath> {
        let mut pieces = Vec::new();
        let mut rest = raw;
        while let Some(start) = rest.find("{{") {
            if start > 0 {
                pieces.push(Piece::Text(rest[..start].to_string()));
            }
            let after = &rest[start + 2..];
            let end = after.find("}}").ok_or(BadPath)?;
            pieces.push(Piece::Slot(Path::parse_relative(&after[..end])?));
            rest = &after[end + 2..];
        }
        if rest.contains("}}") {
            return Err(BadPath);
        }
        if !rest.is_empty() {
            pieces.push(Piece::Text(rest.to_string()));
        }
        Ok(Self(pieces))
    }

    fn has_slot(&self) -> bool {
        self.0.iter().any(|piece| matches!(piece, Piece::Slot(_)))
    }

    /// Fill the placeholders. A placeholder with nothing behind it is empty.
    pub fn render(&self, item: &Value) -> String {
        let mut out = String::new();
        for piece in &self.0 {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Slot(path) => {
                    if let Some(text) = path.first(item).and_then(scalar_text) {
                        out.push_str(&text);
                    }
                }
            }
        }
        out.trim().to_string()
    }

    /// Fill the placeholders, when every one of them has something behind
    /// it. `None` when one would be left empty.
    pub fn filled(&self, item: &Value) -> Option<String> {
        let mut out = String::new();
        for piece in &self.0 {
            match piece {
                Piece::Text(text) => out.push_str(text),
                Piece::Slot(path) => {
                    let text = path.first(item).and_then(scalar_text)?;
                    if text.is_empty() {
                        return None;
                    }
                    out.push_str(&text);
                }
            }
        }
        Some(out.trim().to_string())
    }
}

/// One mapped value: either read by a path or built by a template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ValueSpec {
    Path(Path),
    Template(Template),
}

impl ValueSpec {
    /// A spec must read something from the item: a constant is almost always
    /// a forgotten `$.`, so it is refused rather than silently accepted.
    pub fn parse(raw: &str) -> Result<Self, BadPath> {
        let raw = raw.trim();
        if raw.starts_with('$') {
            return Ok(Self::Path(Path::parse(raw)?));
        }
        let template = Template::parse(raw)?;
        if template.has_slot() {
            Ok(Self::Template(template))
        } else {
            Err(BadPath)
        }
    }

    /// The value as the item carries it (paths) or as text (templates).
    pub fn value(&self, item: &Value) -> Option<Value> {
        match self {
            Self::Path(path) => path.first(item).cloned(),
            Self::Template(template) => {
                let text = template.render(item);
                (!text.is_empty()).then_some(Value::String(text))
            }
        }
    }

    pub fn text(&self, item: &Value) -> Option<String> {
        self.value(item)
            .as_ref()
            .and_then(scalar_text)
            .filter(|text| !text.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn paths_read_nested_values_and_fan_out_over_arrays() {
        let item = json!({
            "id": 7,
            "who": { "name": "Anna" },
            "guests": [ { "mail": "a@example.test" }, { "mail": "b@example.test" }, {} ],
            "tags": ["x", "y"]
        });
        assert_eq!(Path::parse("$.id").unwrap().first(&item), Some(&json!(7)));
        assert_eq!(
            Path::parse("$.who.name").unwrap().first(&item),
            Some(&json!("Anna"))
        );
        assert_eq!(Path::parse("$.guests[*].mail").unwrap().all(&item).len(), 2);
        assert_eq!(Path::parse("$.tags[*]").unwrap().all(&item).len(), 2);
        assert_eq!(
            Path::parse("$.tags[1]").unwrap().first(&item),
            Some(&json!("y"))
        );
        assert!(
            Path::parse("$.missing.deeper")
                .unwrap()
                .first(&item)
                .is_none()
        );
    }

    #[test]
    fn malformed_paths_and_templates_are_refused() {
        for raw in ["id", "$id", "$.", "$.a..b", "$.a[", "$.a[x]", "$.a b"] {
            assert!(Path::parse(raw).is_err(), "{raw} should not parse");
        }
        for raw in ["{{", "{{}}", "a }} b", "{{a", "plain text", ""] {
            assert!(ValueSpec::parse(raw).is_err(), "{raw} should not parse");
        }
    }

    #[test]
    fn templates_fill_placeholders_and_tolerate_missing_values() {
        let item = json!({ "from": { "name": "Anna" }, "subject": "Offer" });
        let spec = ValueSpec::parse("{{from.name}}: {{subject}}").unwrap();
        assert_eq!(spec.text(&item).unwrap(), "Anna: Offer");
        let spec = ValueSpec::parse("{{missing}} {{subject}}").unwrap();
        assert_eq!(spec.text(&item).unwrap(), "Offer");
        let spec = ValueSpec::parse("{{missing}}").unwrap();
        assert!(spec.text(&item).is_none());
    }
}
