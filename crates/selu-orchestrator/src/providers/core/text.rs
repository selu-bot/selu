//! Reading the words out of a page, and tags out of a feed.
//!
//! A small, forgiving reader: real pages are rarely well-formed, and all core
//! wants from them is their text. Nothing here runs or interprets what a
//! page contains.

/// Elements whose content is not text a person reads.
const SKIPPED: &[&str] = &["script", "style", "noscript", "template", "svg", "iframe"];
/// Elements that end a line.
const BLOCKS: &[&str] = &[
    "p",
    "div",
    "br",
    "li",
    "ul",
    "ol",
    "tr",
    "table",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "main",
    "aside",
    "blockquote",
    "pre",
    "hr",
    "dt",
    "dd",
    "form",
    "option",
    "title",
    "figure",
    "figcaption",
    "details",
    "summary",
];

/// One piece of markup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Token {
    Open {
        name: String,
        attributes: Vec<(String, String)>,
        /// `<br/>`: opens and closes at once.
        closed: bool,
    },
    Close(String),
    Text(String),
}

/// Replace character references: the named ones that occur in practice and
/// every numeric one.
pub fn decode_entities(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let end = after
            .char_indices()
            .take(12)
            .find(|(_, ch)| *ch == ';')
            .map(|(index, _)| index);
        let decoded = end.and_then(|end| {
            let name = &after[..end];
            let ch = match name {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some(' '),
                "ndash" => Some('–'),
                "mdash" => Some('—'),
                "hellip" => Some('…'),
                "auml" => Some('ä'),
                "ouml" => Some('ö'),
                "uuml" => Some('ü'),
                "Auml" => Some('Ä'),
                "Ouml" => Some('Ö'),
                "Uuml" => Some('Ü'),
                "szlig" => Some('ß'),
                "euro" => Some('€'),
                "copy" => Some('©'),
                "laquo" => Some('«'),
                "raquo" => Some('»'),
                "lsquo" | "rsquo" => Some('’'),
                "ldquo" => Some('“'),
                "rdquo" => Some('”'),
                _ => name
                    .strip_prefix("#x")
                    .or_else(|| name.strip_prefix("#X"))
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .or_else(|| name.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                    .and_then(char::from_u32),
            };
            ch.map(|ch| (ch, end))
        });
        match decoded {
            Some((ch, end)) => {
                out.push(ch);
                rest = &after[end + 1..];
            }
            None => {
                out.push('&');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn read_attributes(raw: &str) -> Vec<(String, String)> {
    let mut attributes = Vec::new();
    let mut rest = raw.trim();
    while !rest.is_empty() && attributes.len() < 32 {
        let name_end = rest
            .find(|ch: char| ch == '=' || ch.is_whitespace())
            .unwrap_or(rest.len());
        let name = rest[..name_end].trim().to_ascii_lowercase();
        rest = rest[name_end..].trim_start();
        let mut value = String::new();
        if let Some(after) = rest.strip_prefix('=') {
            let after = after.trim_start();
            match after.chars().next() {
                Some(quote @ ('"' | '\'')) => {
                    let inner = &after[1..];
                    let end = inner.find(quote).unwrap_or(inner.len());
                    value = decode_entities(&inner[..end]);
                    rest = inner.get(end + 1..).unwrap_or("").trim_start();
                }
                _ => {
                    let end = after
                        .find(|ch: char| ch.is_whitespace())
                        .unwrap_or(after.len());
                    value = decode_entities(&after[..end]);
                    rest = after[end..].trim_start();
                }
            }
        }
        if !name.is_empty() && name != "/" {
            attributes.push((name, value));
        }
    }
    attributes
}

/// Split markup into tags and text. Comments, processing instructions and
/// doctypes are left out; a CDATA section is text as written.
pub fn tokens(markup: &str) -> Vec<Token> {
    let mut found = Vec::new();
    let mut rest = markup;
    while !rest.is_empty() {
        let Some(open) = rest.find('<') else {
            found.push(Token::Text(decode_entities(rest)));
            break;
        };
        if open > 0 {
            found.push(Token::Text(decode_entities(&rest[..open])));
        }
        let tag = &rest[open..];
        if let Some(inner) = tag.strip_prefix("<![CDATA[") {
            let end = inner.find("]]>").unwrap_or(inner.len());
            found.push(Token::Text(inner[..end].to_string()));
            rest = inner.get(end + 3..).unwrap_or("");
        } else if let Some(inner) = tag.strip_prefix("<!--") {
            let end = inner.find("-->").unwrap_or(inner.len());
            rest = inner.get(end + 3..).unwrap_or("");
        } else if tag.starts_with("<!") || tag.starts_with("<?") {
            let end = tag.find('>').unwrap_or(tag.len() - 1);
            rest = &tag[end + 1..];
        } else {
            let Some(end) = tag.find('>') else {
                // An unfinished tag at the end: nothing more to read.
                break;
            };
            let inner = &tag[1..end];
            rest = &tag[end + 1..];
            if let Some(name) = inner.strip_prefix('/') {
                found.push(Token::Close(name.trim().to_ascii_lowercase()));
                continue;
            }
            let closed = inner.ends_with('/');
            let inner = inner.trim_end_matches('/');
            let name_end = inner
                .find(|ch: char| ch.is_whitespace())
                .unwrap_or(inner.len());
            let name = inner[..name_end].to_ascii_lowercase();
            // `a < b` in running text is not a tag.
            if !name
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphabetic())
            {
                found.push(Token::Text("<".to_string()));
                rest = &tag[1..];
                continue;
            }
            found.push(Token::Open {
                name,
                attributes: read_attributes(&inner[name_end..]),
                closed,
            });
        }
    }
    found
}

fn tidy_line(line: &str) -> String {
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The title of a page and its text, one line per block, with nothing a
/// person would not read.
pub fn page_text(html: &str) -> (Option<String>, Vec<String>) {
    let mut title: Option<String> = None;
    let mut in_title = false;
    let mut skipping: Option<String> = None;
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let flush = |current: &mut String, lines: &mut Vec<String>| {
        let line = tidy_line(current);
        if !line.is_empty() {
            lines.push(line);
        }
        current.clear();
    };
    for token in tokens(html) {
        match token {
            Token::Open { name, closed, .. } => {
                if skipping.is_some() {
                    continue;
                }
                if name == "title" && title.is_none() {
                    in_title = true;
                    continue;
                }
                if SKIPPED.contains(&name.as_str()) && !closed {
                    skipping = Some(name);
                } else if BLOCKS.contains(&name.as_str()) {
                    flush(&mut current, &mut lines);
                }
            }
            Token::Close(name) => {
                if skipping.as_deref() == Some(name.as_str()) {
                    skipping = None;
                } else if name == "title" {
                    in_title = false;
                } else if skipping.is_none() && BLOCKS.contains(&name.as_str()) {
                    flush(&mut current, &mut lines);
                }
            }
            Token::Text(text) => {
                if skipping.is_some() {
                    continue;
                }
                if in_title {
                    let text = tidy_line(&text);
                    if !text.is_empty() {
                        title = Some(text.chars().take(160).collect());
                    }
                } else {
                    current.push_str(&text);
                }
            }
        }
    }
    flush(&mut current, &mut lines);
    (title, lines)
}

/// Markup as one line of plain text, at most `max` characters.
pub fn plain(markup: &str, max: usize) -> String {
    let (_, lines) = page_text(markup);
    lines.join(" ").chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_a_person_reads_is_taken_from_a_page() {
        let html = r#"<!DOCTYPE html><html><head><title> Firmware &amp; downloads </title>
            <style>p { color: red }</style><script>var a = "<p>not text</p>";</script></head>
            <body><!-- a comment --><h1>Downloads</h1>
            <p>Version&nbsp;2.4 is <b>out</b>.<br>Released 3 &lt; 4 days ago.</p>
            <ul><li>Linux</li><li>macOS</li></ul><noscript>Turn on scripts</noscript>
            <svg><text>icon</text></svg>caf&#233; &#x2764; &unknown; a < b</body></html>"#;
        let (title, lines) = page_text(html);
        assert_eq!(title.as_deref(), Some("Firmware & downloads"));
        assert_eq!(
            lines,
            vec![
                "Downloads",
                "Version 2.4 is out.",
                "Released 3 < 4 days ago.",
                "Linux",
                "macOS",
                "café ❤ &unknown; a < b",
            ]
        );
        assert_eq!(plain("<p>One</p><p>Two three</p>", 7), "One Two");
    }

    #[test]
    fn tags_attributes_and_cdata_are_read() {
        let found = tokens(
            r#"<?xml version="1.0"?><a href="x?a=1&amp;b=2" rel='alternate' hidden><![CDATA[<b>raw</b> & more]]></a><br/>"#,
        );
        assert_eq!(
            found,
            vec![
                Token::Open {
                    name: "a".into(),
                    attributes: vec![
                        ("href".into(), "x?a=1&b=2".into()),
                        ("rel".into(), "alternate".into()),
                        ("hidden".into(), String::new()),
                    ],
                    closed: false,
                },
                Token::Text("<b>raw</b> & more".into()),
                Token::Close("a".into()),
                Token::Open {
                    name: "br".into(),
                    attributes: vec![],
                    closed: true,
                },
            ]
        );
        // Broken markup ends quietly.
        assert_eq!(
            tokens("text <unfinished"),
            vec![Token::Text("text ".into())]
        );
    }
}
