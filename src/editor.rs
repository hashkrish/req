use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use edtui::{EditorEventHandler, EditorMode, EditorState, Index2, Lines};

/// A file-backed edtui buffer: vim editing plus load/save and a modified flag.
pub struct EditorBuffer {
    pub state: EditorState,
    pub path: PathBuf,
    handler: EditorEventHandler,
    saved_hash: u64,
    modified: bool,
}

impl EditorBuffer {
    /// Open `path`, or start an empty buffer if the file does not exist yet
    /// (it will be created on the first `:w`).
    pub fn open(path: PathBuf) -> Result<Self> {
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
        };
        let mut state = EditorState::new(Lines::from(text.as_str()));
        state.set_highlights(crate::ui::highlight::http_highlights(&text));
        let saved_hash = hash_str(&text);
        Ok(Self {
            state,
            path,
            handler: EditorEventHandler::default(),
            saved_hash,
            modified: false,
        })
    }

    pub fn text(&self) -> String {
        String::from(self.state.lines.clone())
    }

    pub fn mode(&self) -> EditorMode {
        self.state.mode
    }

    pub fn cursor(&self) -> Index2 {
        self.state.cursor
    }

    pub fn is_modified(&self) -> bool {
        self.modified
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    pub fn handle_key(&mut self, key: KeyEvent) {
        let key = search_key(self.state.mode, key);
        self.handler.on_key_event(key, &mut self.state);
        self.refresh_modified();
    }

    pub fn handle_paste(&mut self, text: String) {
        self.handler.on_paste_event(text, &mut self.state);
        self.refresh_modified();
    }

    pub fn save(&mut self) -> Result<()> {
        let path = self.path.clone();
        self.save_to(&path)
    }

    pub fn save_to(&mut self, path: &Path) -> Result<()> {
        let text = self.text();
        std::fs::write(path, &text).with_context(|| format!("cannot write {}", path.display()))?;
        self.path = path.to_path_buf();
        self.saved_hash = hash_str(&text);
        self.modified = false;
        Ok(())
    }

    /// Move the cursor to the start of a given line (0-based), clamped to the buffer.
    pub fn goto_line(&mut self, row: usize) {
        let last = self.state.lines.len().saturating_sub(1);
        self.state.cursor = Index2::new(row.min(last), 0);
    }

    /// Append text at the end of the buffer through the paste path, so the
    /// insertion is undoable like any other edit.
    pub fn append_block(&mut self, text: &str) {
        let content = self.text();
        let last_row = content.lines().count().saturating_sub(1);
        let last_col = content
            .lines()
            .last()
            .map(|l| l.chars().count())
            .unwrap_or(0);
        self.state.cursor = Index2::new(last_row, last_col);
        self.handle_paste(text.to_string());
    }

    fn refresh_modified(&mut self) {
        // .http files are small; hashing the buffer per keystroke is cheap
        // and beats trying to track dirtiness through edtui's undo stack.
        let text = self.text();
        self.modified = hash_str(&text) != self.saved_hash;
        self.state
            .set_highlights(crate::ui::highlight::http_highlights(&text));
    }
}

/// edtui only appends to the search pattern for chars with no modifiers, so
/// uppercase letters and shifted symbols (`G`, `?`) are silently dropped.
/// Terminals already deliver the shifted char, so the flag can go.
pub fn search_key(mode: EditorMode, mut key: KeyEvent) -> KeyEvent {
    if mode == EditorMode::Search
        && matches!(key.code, KeyCode::Char(_))
        && key.modifiers == KeyModifiers::SHIFT
    {
        key.modifiers = KeyModifiers::NONE;
    }
    key
}

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_accepts_uppercase() {
        let mut buf = EditorBuffer {
            state: EditorState::new(Lines::from("x\nGET /a")),
            path: PathBuf::new(),
            handler: EditorEventHandler::default(),
            saved_hash: 0,
            modified: false,
        };
        buf.handle_key(KeyEvent::new(KeyCode::Char('/'), KeyModifiers::NONE));
        for c in ['G', 'E', 'T'] {
            buf.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT));
        }
        assert_eq!(buf.state.search_pattern(), "GET");
        assert_eq!(buf.cursor(), Index2::new(1, 0));
    }

    #[test]
    fn shift_kept_outside_search() {
        let key = KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT);
        assert_eq!(search_key(EditorMode::Normal, key), key);
    }
}
