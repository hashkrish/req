use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use edtui::{EditorEventHandler, EditorMode, EditorState, Lines};

use crate::client::ResponseData;

/// Bodies larger than this render truncated; the full body is still in
/// memory for `:sav` and yanking is discouraged at that size anyway.
const MAX_RENDER_BYTES: usize = 512 * 1024;

/// The response pane: response data plus a navigable (read-only) edtui view.
pub struct ResponseView {
    pub data: ResponseData,
    pub label: String,
    pub show_headers: bool,
    pub raw: bool,
    pub state: EditorState,
    handler: EditorEventHandler,
}

impl ResponseView {
    pub fn new(data: ResponseData, label: String) -> Self {
        let mut view = Self {
            data,
            label,
            show_headers: false,
            raw: false,
            state: EditorState::default(),
            handler: EditorEventHandler::default(),
        };
        view.rebuild();
        view
    }

    pub fn toggle_headers(&mut self) {
        self.show_headers = !self.show_headers;
        self.rebuild();
    }

    pub fn toggle_raw(&mut self) {
        self.raw = !self.raw;
        self.rebuild();
    }

    /// Body as rendered (pretty or raw) — what `:sav` writes and `y` copies.
    pub fn body_text(&self) -> String {
        if self.raw {
            String::from_utf8_lossy(&self.data.body).into_owned()
        } else {
            pretty_body(&self.data)
        }
    }

    /// True when the rendered body looks like JSON (drives highlighting).
    pub fn is_json(&self) -> bool {
        !self.raw
            && (self
                .data
                .content_type()
                .is_some_and(|ct| ct.contains("json"))
                || matches!(self.data.body.first(), Some(b'{') | Some(b'[')))
            && serde_json::from_slice::<serde_json::Value>(&self.data.body).is_ok()
    }

    /// Forward navigation keys to edtui, blocking anything that would edit.
    /// The response buffer is a view, not a document.
    pub fn handle_key(&mut self, key: KeyEvent) {
        if self.state.mode == EditorMode::Insert {
            // Shouldn't happen (insert entry is blocked), but escape-hatch it.
            self.state.mode = EditorMode::Normal;
            return;
        }
        if self.state.mode == EditorMode::Normal || self.state.mode == EditorMode::Visual {
            let blocked = matches!(
                key.code,
                KeyCode::Char(
                    'i' | 'a' | 'o' | 'O' | 'A' | 'I' | 'c' | 'C' | 'd' | 'D' | 'x' | 'X'
                        | 's' | 'S' | 'p' | 'P' | 'r' | 'R' | 'J'
                ) if !key.modifiers.contains(KeyModifiers::CONTROL)
            ) || matches!(key.code, KeyCode::Char('u') if key.modifiers.is_empty())
                || matches!(key.code, KeyCode::Char('r') if key.modifiers.contains(KeyModifiers::CONTROL))
                || key.code == KeyCode::Enter
                || key.code == KeyCode::Backspace
                || key.code == KeyCode::Delete;
            if blocked {
                return;
            }
        }
        let key = crate::editor::search_key(self.state.mode, key);
        self.handler.on_key_event(key, &mut self.state);
    }

    pub fn mode(&self) -> EditorMode {
        self.state.mode
    }

    /// Replay a two-key chord that wasn't an app chord (e.g. gg).
    pub fn replay_chord(&mut self, prefix: char, key: KeyEvent) {
        self.handle_key(KeyEvent::new(KeyCode::Char(prefix), KeyModifiers::NONE));
        self.handle_key(key);
    }

    fn rebuild(&mut self) {
        let mut text = String::new();
        if self.show_headers {
            text.push_str(&format!(
                "{} {} {}\n",
                self.data.version, self.data.status, self.data.reason
            ));
            for (k, v) in &self.data.headers {
                text.push_str(&format!("{k}: {v}\n"));
            }
            text.push('\n');
        }
        let body = self.body_text();
        if body.len() > MAX_RENDER_BYTES {
            let mut cut = MAX_RENDER_BYTES;
            while cut > 0 && !body.is_char_boundary(cut) {
                cut -= 1;
            }
            text.push_str(&body[..cut]);
            text.push_str(&format!(
                "\n··· truncated ({} total, :sav <path> to write the full body)",
                crate::client::format_size(self.data.body.len())
            ));
        } else {
            text.push_str(&body);
        }
        self.state = EditorState::new(Lines::from(text.as_str()));
        let header_rows = if self.show_headers {
            1 + self.data.headers.len()
        } else {
            0
        };
        self.state
            .set_highlights(crate::ui::highlight::response_highlights(
                &text,
                header_rows,
                self.is_json(),
            ));
    }
}

fn pretty_body(data: &ResponseData) -> String {
    if data.body.is_empty() {
        return String::new();
    }
    if looks_binary(&data.body) {
        return format!(
            "<binary body: {}> (:sav <path> to write it to a file)",
            crate::client::format_size(data.body.len())
        );
    }
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&data.body)
        && let Ok(pretty) = serde_json::to_string_pretty(&v)
    {
        return pretty;
    }
    String::from_utf8_lossy(&data.body).into_owned()
}

fn looks_binary(body: &[u8]) -> bool {
    body.iter().take(8192).any(|&b| b == 0)
}
