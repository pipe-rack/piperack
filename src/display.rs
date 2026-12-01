//! Log rows shared by rendering, filtering, search, scrolling, and selection.

use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use crate::output::{format_json, sanitize_text, strip_process_prefix};

#[derive(Debug)]
pub struct LogRow {
    pub process: usize,
    pub position: (u64, usize),
    pub text: String,
    pub ansi: Option<String>,
}

impl LogRow {
    pub fn append(
        rows: &mut Vec<Self>,
        process: usize,
        name: &str,
        sequence: u64,
        raw: &str,
        filter: Option<&str>,
        json: bool,
    ) {
        let raw = strip_process_prefix(name, raw);
        let plain = sanitize_text(raw, true);
        if filter.is_some_and(|query| !plain.contains(query)) {
            return;
        }

        let formatted = if json { format_json(&plain) } else { plain };
        let mut original = raw.split('\n');
        rows.extend(formatted.split('\n').enumerate().map(|(part, line)| {
            let text = line.rsplit('\r').next().unwrap_or("");
            let ansi = original
                .next()
                .filter(|line| !json && line.contains('\x1b'))
                .map(|line| line.rsplit('\r').next().unwrap_or("").to_string());
            Self {
                process,
                position: (sequence, part),
                text: text.to_string(),
                ansi,
            }
        }));
    }
}

pub fn width(text: &str) -> usize {
    text.width()
}

pub fn fit(text: &str, columns: usize) -> &str {
    let mut used = 0;
    for (offset, grapheme) in text.grapheme_indices(true) {
        used += width(grapheme);
        if used > columns {
            return &text[..offset];
        }
    }
    text
}

pub fn expand_tabs(text: &str, mut column: usize) -> String {
    let mut expanded = String::new();
    for grapheme in text.graphemes(true) {
        if grapheme == "\t" {
            let spaces = 8 - column % 8;
            expanded.extend(std::iter::repeat_n(' ', spaces));
            column += spaces;
        } else if !grapheme.chars().all(char::is_control) {
            expanded.push_str(grapheme);
            column += width(grapheme);
        }
    }
    expanded
}
