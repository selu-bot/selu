//! What is said aloud of a written answer, and what is not.
//!
//! Tables, code, pictures and links are for the eye. A voice says the
//! sentences around them and one short pointer to the conversation, where
//! the answer stands in full as it was written.

use super::say;

/// One piece of an answer made ready for a voice.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Spoken {
    /// What to say. May be empty when the piece was only for the eye.
    pub text: String,
    /// Something was left out that can be seen in the conversation.
    pub left_out: bool,
}

/// The sentence that points to the conversation.
pub fn pointer(language: &str) -> &'static str {
    say(
        language,
        "I've put the details in the chat for you.",
        "Die Einzelheiten habe ich dir in den Chat geschrieben.",
    )
}

fn is_table_line(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('|') && line.matches('|').count() >= 2
}

/// Take what is only for the eye out of a line and say whether something
/// was taken.
fn speak_line(line: &str) -> (String, bool) {
    let mut out = String::new();
    let mut left_out = false;
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Images: ![alt](target) — nothing of it is said.
        if c == '!' && chars.get(i + 1) == Some(&'[') {
            if let Some((_, end)) = link_at(&chars, i + 1) {
                left_out = true;
                i = end;
                continue;
            }
        }
        // Links: [words](target) — the words are said.
        if c == '[' {
            if let Some((label, end)) = link_at(&chars, i) {
                out.push_str(&label);
                i = end;
                continue;
            }
        }
        // A bare address is not read out.
        if (c == 'h' || c == 'w') && is_address_start(&chars, i) {
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            left_out = true;
            continue;
        }
        // Inline code keeps its words, without the ticks; emphasis marks go.
        if c == '`' || c == '*' || c == '_' && is_emphasis_mark(&chars, i) {
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    // Headings, quotes and list marks are layout.
    let trimmed = out.trim_start();
    let trimmed = trimmed.trim_start_matches(['#', '>']).trim_start();
    let trimmed = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("• "))
        .unwrap_or(trimmed);
    (
        trimmed.split_whitespace().collect::<Vec<_>>().join(" "),
        left_out,
    )
}

fn is_emphasis_mark(chars: &[char], at: usize) -> bool {
    let before = at.checked_sub(1).and_then(|i| chars.get(i));
    let after = chars.get(at + 1);
    // An underscore inside a word (snake_case) is part of the word.
    !(before.is_some_and(|c| c.is_alphanumeric()) && after.is_some_and(|c| c.is_alphanumeric()))
}

fn is_address_start(chars: &[char], at: usize) -> bool {
    let rest: String = chars[at..].iter().take(8).collect();
    let starts_word = at == 0 || !chars[at - 1].is_alphanumeric();
    starts_word
        && (rest.starts_with("http://") || rest.starts_with("https://") || rest.starts_with("www."))
}

/// A markdown link starting at `[`: its label and the index after `)`.
fn link_at(chars: &[char], at: usize) -> Option<(String, usize)> {
    let close = (at + 1..chars.len()).find(|&i| chars[i] == ']')?;
    if chars.get(close + 1) != Some(&'(') {
        return None;
    }
    let end = (close + 2..chars.len()).find(|&i| chars[i] == ')')?;
    Some((chars[at + 1..close].iter().collect(), end + 1))
}

/// Make a whole written answer ready for a voice. The pointer to the
/// conversation is added once, at the end, when something was left out.
#[cfg(test)]
pub fn for_speech(written: &str, language: &str) -> Spoken {
    let mut chunker = SpeechChunker::new(language);
    let mut text = chunker.push(written).join(" ");
    let rest = chunker.finish();
    if !rest.text.is_empty() {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(&rest.text);
    }
    Spoken {
        text,
        left_out: rest.left_out,
    }
}

/// Turns an answer that arrives in pieces into pieces a voice can say:
/// whole sentences, never a half-read table or a block of code.
pub struct SpeechChunker {
    language: String,
    /// Text that has arrived and is not yet a whole line.
    partial: String,
    /// Whole spoken sentences waiting to be given out.
    ready: String,
    in_code: bool,
    left_out: bool,
}

/// A piece is given out once it is at least this long …
const MIN_PIECE: usize = 60;
/// … and never longer than this (a voice service takes about 500 tokens
/// at a time).
pub const MAX_PIECE: usize = 1200;

impl SpeechChunker {
    pub fn new(language: &str) -> Self {
        Self {
            language: language.to_string(),
            partial: String::new(),
            ready: String::new(),
            in_code: false,
            left_out: false,
        }
    }

    fn take_line(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            self.in_code = !self.in_code;
            self.left_out = true;
            return;
        }
        if self.in_code {
            return;
        }
        if is_table_line(trimmed) {
            self.left_out = true;
            return;
        }
        // A rule or an empty line says nothing.
        if trimmed
            .chars()
            .all(|c| matches!(c, '-' | '=' | '*' | '_' | ' '))
        {
            return;
        }
        let (spoken, left_out) = speak_line(trimmed);
        self.left_out |= left_out;
        if spoken.is_empty() {
            return;
        }
        if !self.ready.is_empty() {
            self.ready.push(' ');
        }
        self.ready.push_str(&spoken);
        // A list item or a heading is a sentence of its own to the ear.
        if !spoken.ends_with(['.', '!', '?', ':', ';', '…']) {
            self.ready.push('.');
        }
    }

    /// Take the next piece of the written answer; get back what can be
    /// said now.
    pub fn push(&mut self, delta: &str) -> Vec<String> {
        self.partial.push_str(delta);
        while let Some(end) = self.partial.find('\n') {
            let line: String = self.partial.drain(..=end).collect();
            self.take_line(&line);
        }
        // Outside code and tables, sentences that are complete can go
        // before their line ends.
        if !self.in_code
            && !is_table_line(&self.partial)
            && !self.partial.trim_start().starts_with('`')
        {
            if let Some(end) = last_sentence_end(&self.partial) {
                let sentences: String = self.partial.drain(..end).collect();
                self.take_line(&sentences);
            }
        }
        let mut out = Vec::new();
        while self.ready.len() >= MIN_PIECE {
            out.push(self.take_piece());
        }
        out
    }

    fn take_piece(&mut self) -> String {
        if self.ready.len() <= MAX_PIECE {
            return std::mem::take(&mut self.ready);
        }
        let mut cut = MAX_PIECE;
        while !self.ready.is_char_boundary(cut) {
            cut -= 1;
        }
        let cut = self.ready[..cut]
            .rfind(['.', '!', '?', ' '])
            .map_or(cut, |i| i + 1);
        let piece: String = self.ready.drain(..cut).collect();
        self.ready = self.ready.trim_start().to_string();
        piece.trim().to_string()
    }

    /// The answer is complete: what is left to say, with the pointer to
    /// the conversation when something was left out.
    pub fn finish(&mut self) -> Spoken {
        let rest = std::mem::take(&mut self.partial);
        self.take_line(&rest);
        let mut text = std::mem::take(&mut self.ready);
        if self.left_out {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(pointer(&self.language));
        }
        Spoken {
            text,
            left_out: self.left_out,
        }
    }
}

/// The index just after the last sentence end that is followed by a space.
fn last_sentence_end(text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    (1..bytes.len())
        .rev()
        .find(|&i| bytes[i] == b' ' && matches!(bytes[i - 1], b'.' | b'!' | b'?'))
        // "1. " or "z. B. " is not the end of a sentence.
        .filter(|&i| i >= 3 && !bytes[i - 2].is_ascii_digit() && bytes[i - 3] != b' ')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_sentences_are_said_as_they_are() {
        let spoken = for_speech("It rains tomorrow. Take an umbrella.", "en");
        assert_eq!(spoken.text, "It rains tomorrow. Take an umbrella.");
        assert!(!spoken.left_out);
    }

    #[test]
    fn tables_code_pictures_and_addresses_become_one_pointer() {
        let written = "Here are your trains:\n\n| Time | Platform |\n|---|---|\n| 8:02 | 4 |\n\n\
                       ```sh\ncurl example.test\n```\n\
                       ![map](artifact:1)\nMore at https://bahn.example/x?y=1 or on [the timetable](https://bahn.example).\n";
        let spoken = for_speech(written, "en");
        assert_eq!(
            spoken.text,
            "Here are your trains: More at or on the timetable. I've put the details in the chat for you."
        );
        assert!(spoken.left_out);
        for hidden in ["8:02", "curl", "artifact", "https", "|", "`"] {
            assert!(!spoken.text.contains(hidden), "{hidden}: {}", spoken.text);
        }
        let german = for_speech("```\nx\n```", "de");
        assert_eq!(
            german.text,
            "Die Einzelheiten habe ich dir in den Chat geschrieben."
        );
    }

    #[test]
    fn layout_marks_are_not_read_out() {
        let spoken = for_speech("## Plan\n- **Buy** bread\n- call `anna_b`\n> done", "en");
        assert_eq!(spoken.text, "Plan. Buy bread. call anna_b. done.");
    }

    #[test]
    fn an_answer_in_pieces_is_given_out_in_whole_sentences() {
        let mut chunker = SpeechChunker::new("en");
        let mut said = Vec::new();
        let answer = "The meeting with Anna is on Thursday at ten in the morning. \
                      Before that you wanted to call the dentist about the appointment. \
                      | a | b |\n| 1 | 2 |\nThat is all for this week.";
        // As a model streams it: a few characters at a time.
        let chars: Vec<char> = answer.chars().collect();
        for piece in chars.chunks(7) {
            said.extend(chunker.push(&piece.iter().collect::<String>()));
        }
        let rest = chunker.finish();
        assert!(!said.is_empty(), "{said:?}");
        for piece in &said {
            assert!(
                piece.ends_with('.'),
                "a piece ends with its sentence: {piece:?}"
            );
            assert!(piece.len() <= MAX_PIECE);
        }
        let all = format!("{} {}", said.join(" "), rest.text);
        assert!(all.contains("Thursday at ten"));
        assert!(all.contains("That is all for this week."));
        assert!(!all.contains('|'));
        assert!(all.ends_with("I've put the details in the chat for you."));
    }

    #[test]
    fn a_very_long_sentence_is_cut_between_words() {
        let mut chunker = SpeechChunker::new("en");
        let long = "word ".repeat(600);
        let pieces = chunker.push(&format!("{long}\n"));
        assert!(pieces.len() >= 2);
        assert!(pieces.iter().all(|piece| piece.len() <= MAX_PIECE));
    }
}
