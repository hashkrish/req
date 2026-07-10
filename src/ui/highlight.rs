//! Lightweight, terminal-palette-respecting syntax highlighting.
//!
//! Produces edtui `Highlight` ranges from small line-based lexers instead of
//! syntect themes, so colors follow the user's terminal scheme. Columns are
//! char indices (edtui's buffer is chars, not bytes).

use edtui::{Highlight, Index2};
use ratatui::style::{Color, Modifier, Style};

const METHODS: &[&str] = &[
    "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS", "TRACE", "CONNECT",
];

fn span(row: usize, start: usize, end_incl: usize, style: Style) -> Highlight {
    Highlight::new(Index2::new(row, start), Index2::new(row, end_incl), style)
}

fn style_comment() -> Style {
    Style::default().fg(Color::DarkGray)
}
fn style_separator() -> Style {
    Style::default()
        .fg(Color::Magenta)
        .add_modifier(Modifier::BOLD)
}
fn style_method() -> Style {
    Style::default()
        .fg(Color::Green)
        .add_modifier(Modifier::BOLD)
}
fn style_url() -> Style {
    Style::default().fg(Color::Cyan)
}
fn style_header_key() -> Style {
    Style::default().fg(Color::Blue)
}
fn style_variable() -> Style {
    Style::default().fg(Color::Yellow)
}
fn style_json_key() -> Style {
    Style::default().fg(Color::Blue)
}
fn style_json_string() -> Style {
    Style::default().fg(Color::Green)
}
fn style_json_number() -> Style {
    Style::default().fg(Color::Magenta)
}
fn style_json_literal() -> Style {
    Style::default().fg(Color::Yellow)
}

/// Highlights for a .http buffer.
pub fn http_highlights(text: &str) -> Vec<Highlight> {
    let mut out = Vec::new();

    // Mirrors the parser's block structure: preamble -> request line ->
    // headers -> body, reset at every ### separator.
    #[derive(PartialEq)]
    enum Section {
        Preamble,
        Headers,
        Body,
    }
    let mut section = Section::Preamble;

    for (row, line) in text.lines().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        let n = chars.len();
        if n == 0 {
            if section == Section::Headers {
                section = Section::Body;
            }
            continue;
        }
        let indent = chars.iter().take_while(|c| c.is_whitespace()).count();
        let trimmed: String = chars[indent..].iter().collect();

        if trimmed.starts_with("###") {
            section = Section::Preamble;
            out.push(span(row, 0, n - 1, style_separator()));
            continue;
        }
        if trimmed.starts_with('#') || trimmed.starts_with("//") {
            out.push(span(row, 0, n - 1, style_comment()));
            continue;
        }

        match section {
            Section::Preamble => {
                if trimmed.starts_with('@') && trimmed.contains('=') {
                    let eq = indent + trimmed.chars().position(|c| c == '=').unwrap();
                    out.push(span(row, indent, eq.saturating_sub(1), style_variable()));
                } else {
                    // Request line: [METHOD] URL
                    let word: String = trimmed.chars().take_while(|c| !c.is_whitespace()).collect();
                    let upper = word.to_ascii_uppercase();
                    if METHODS.contains(&upper.as_str()) {
                        out.push(span(
                            row,
                            indent,
                            indent + word.chars().count() - 1,
                            style_method(),
                        ));
                        let url_start = indent
                            + word.chars().count()
                            + chars[indent + word.chars().count()..]
                                .iter()
                                .take_while(|c| c.is_whitespace())
                                .count();
                        if url_start < n {
                            out.push(span(row, url_start, n - 1, style_url()));
                        }
                    } else {
                        out.push(span(row, indent, n - 1, style_url()));
                    }
                    section = Section::Headers;
                }
            }
            Section::Headers => {
                if trimmed.starts_with('?') || trimmed.starts_with('&') {
                    // Multi-line URL continuation.
                    out.push(span(row, indent, n - 1, style_url()));
                } else if let Some(colon) = trimmed.chars().position(|c| c == ':')
                    && colon > 0
                {
                    out.push(span(row, indent, indent + colon - 1, style_header_key()));
                }
            }
            Section::Body => {
                json_line_highlights(row, &chars, &mut out);
            }
        }

        // {{variable}} overlays win over anything underneath.
        overlay_template_vars(row, &chars, &mut out);
    }
    out
}

/// Highlights treating the whole text as JSON.
#[cfg(test)]
pub fn json_highlights(text: &str) -> Vec<Highlight> {
    let mut out = Vec::new();
    for (row, line) in text.lines().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        json_line_highlights(row, &chars, &mut out);
    }
    out
}

/// Response view: optional header block on top, then the body
/// (JSON-lexed only when the body actually is JSON).
pub fn response_highlights(text: &str, header_rows: usize, json_body: bool) -> Vec<Highlight> {
    let mut out = Vec::new();
    for (row, line) in text.lines().enumerate() {
        let chars: Vec<char> = line.chars().collect();
        if chars.is_empty() {
            continue;
        }
        if row < header_rows {
            if row == 0 {
                out.push(span(row, 0, chars.len() - 1, style_separator()));
            } else if let Some(colon) = chars.iter().position(|&c| c == ':')
                && colon > 0
            {
                out.push(span(row, 0, colon - 1, style_header_key()));
            }
        } else if json_body {
            json_line_highlights(row, &chars, &mut out);
        }
    }
    out
}

/// Single-line JSON-ish lexer: strings (key vs value), numbers, literals.
fn json_line_highlights(row: usize, chars: &[char], out: &mut Vec<Highlight>) {
    let n = chars.len();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        if c == '"' {
            // String: scan to the closing quote, honoring escapes.
            let start = i;
            i += 1;
            while i < n {
                if chars[i] == '\\' {
                    i += 2;
                    continue;
                }
                if chars[i] == '"' {
                    break;
                }
                i += 1;
            }
            let end = i.min(n - 1);
            // Key if the next non-space char is ':'.
            let mut j = end + 1;
            while j < n && chars[j] == ' ' {
                j += 1;
            }
            let style = if j < n && chars[j] == ':' {
                style_json_key()
            } else {
                style_json_string()
            };
            out.push(span(row, start, end, style));
            i = end + 1;
        } else if c.is_ascii_digit() || (c == '-' && i + 1 < n && chars[i + 1].is_ascii_digit()) {
            let start = i;
            i += 1;
            while i < n
                && (chars[i].is_ascii_digit() || matches!(chars[i], '.' | 'e' | 'E' | '+' | '-'))
            {
                i += 1;
            }
            out.push(span(row, start, i - 1, style_json_number()));
        } else if c.is_ascii_alphabetic() {
            let start = i;
            while i < n && chars[i].is_ascii_alphabetic() {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            if matches!(word.as_str(), "true" | "false" | "null") {
                out.push(span(row, start, i - 1, style_json_literal()));
            }
        } else {
            i += 1;
        }
    }
}

/// Mark every `{{...}}` occurrence on the line.
fn overlay_template_vars(row: usize, chars: &[char], out: &mut Vec<Highlight>) {
    let n = chars.len();
    let mut i = 0;
    while i + 1 < n {
        if chars[i] == '{' && chars[i + 1] == '{' {
            let start = i;
            let mut j = i + 2;
            while j + 1 < n && !(chars[j] == '}' && chars[j + 1] == '}') {
                j += 1;
            }
            if j + 1 < n {
                out.push(span(
                    row,
                    start,
                    j + 1,
                    style_variable().add_modifier(Modifier::BOLD),
                ));
                i = j + 2;
                continue;
            }
        }
        i += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn covered(hls: &[Highlight], row: usize, col: usize) -> Vec<Style> {
        hls.iter()
            .filter(|h| h.contains(&Index2::new(row, col)))
            .map(|h| h.style)
            .collect()
    }

    #[test]
    fn request_line_method_and_url() {
        let hls = http_highlights("POST https://x.example/a\n");
        assert!(covered(&hls, 0, 0).contains(&style_method())); // P
        assert!(covered(&hls, 0, 3).contains(&style_method())); // T
        assert!(covered(&hls, 0, 5).contains(&style_url())); // h of https
    }

    #[test]
    fn header_key_after_request_line() {
        let hls = http_highlights("GET https://x.example\nAccept: application/json\n");
        assert!(covered(&hls, 1, 0).contains(&style_header_key()));
        assert!(covered(&hls, 1, 3).contains(&style_header_key())); // 'e' of Accept
        assert!(covered(&hls, 1, 8).is_empty()); // value unstyled
    }

    #[test]
    fn body_json_not_treated_as_headers() {
        // "a": 1 contains a colon but sits in the body section.
        let hls = http_highlights("POST https://x.example\n\n{\"a\": 1}\n");
        let styles = covered(&hls, 2, 1); // the "a" key string
        assert!(styles.contains(&style_json_key()));
    }

    #[test]
    fn separator_and_comment_lines() {
        let hls = http_highlights("### Title\n# comment\nGET https://x.example\n");
        assert!(covered(&hls, 0, 4).contains(&style_separator()));
        assert!(covered(&hls, 1, 2).contains(&style_comment()));
    }

    #[test]
    fn template_var_overlay() {
        let hls = http_highlights("GET {{base}}/users\n");
        let styles = covered(&hls, 0, 6); // inside {{base}}
        assert!(styles.contains(&style_variable().add_modifier(Modifier::BOLD)));
    }

    #[test]
    fn json_values_and_literals() {
        let hls = json_highlights("{\"k\": \"v\", \"n\": -1.5e3, \"b\": true}\n");
        assert!(covered(&hls, 0, 1).contains(&style_json_key()));
        assert!(covered(&hls, 0, 7).contains(&style_json_string()));
        assert!(covered(&hls, 0, 17).contains(&style_json_number()));
        assert!(covered(&hls, 0, 30).contains(&style_json_literal()));
    }

    #[test]
    fn unicode_columns_are_char_based() {
        // 4 chars of emoji-ish prefix then a number; col must be char index.
        let hls = json_highlights("\"héllo\": 42\n");
        assert!(covered(&hls, 0, 9).contains(&style_json_number()));
    }
}
