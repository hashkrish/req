use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent};
use edtui::actions::{
    Composed, Execute, SwitchMode, cpaste::Paste, insert::InsertChar, motion::MoveBackward,
};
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
        if self.state.mode == EditorMode::Normal
            && key.code == KeyCode::Char('p')
            && key.modifiers.is_empty()
        {
            self.paste_yanked_at_cursor();
        } else {
            self.handler.on_key_event(key, &mut self.state);
        }
        self.refresh_modified();
    }

    pub fn handle_paste(&mut self, text: String) {
        if self.state.mode == EditorMode::Normal {
            self.paste_text_at_cursor(text);
        } else {
            self.handler.on_paste_event(text, &mut self.state);
        }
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

    /// Paste the yank register at the cursor, not after it (edtui's default `p`).
    fn paste_yanked_at_cursor(&mut self) {
        // edtui's `Paste` inserts after the cursor; in insert mode, stepping back
        // one column first lands the insertion at the normal-mode cursor.
        if self.state.cursor.col == 0 && self.cursor_line_has_text() {
            self.paste_text_at_cursor(self.clipboard_text());
            return;
        }
        let mut action = Composed::new(SwitchMode(EditorMode::Insert));
        if self.state.cursor.col > 0 {
            action = action.chain(MoveBackward(1));
        }
        action = action.chain(Paste).chain(SwitchMode(EditorMode::Normal));
        action.execute(&mut self.state);
    }

    fn cursor_line_has_text(&self) -> bool {
        self.state
            .lines
            .len_col(self.state.cursor.row)
            .is_some_and(|len| len > 0)
    }

    fn clipboard_text(&self) -> String {
        arboard::Clipboard::new()
            .and_then(|mut clip| clip.get_text())
            .unwrap_or_default()
    }

    /// Paste arbitrary text at the cursor in normal mode (bracketed paste).
    fn paste_text_at_cursor(&mut self, text: String) {
        let restore = self.state.mode;
        self.state.execute(SwitchMode(EditorMode::Insert));
        for ch in text.chars() {
            self.state.execute(InsertChar(ch));
        }
        self.state.execute(SwitchMode(restore));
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

fn hash_str(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    s.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn test_buffer(text: &str) -> EditorBuffer {
        let path =
            std::env::temp_dir().join(format!("req-editor-test-{}.http", std::process::id()));
        std::fs::write(&path, text).unwrap();
        EditorBuffer::open(path).unwrap()
    }

    fn set_system_clipboard(text: &str) {
        arboard::Clipboard::new()
            .and_then(|mut clip| clip.set_text(text.to_string()))
            .unwrap();
    }

    #[test]
    fn normal_p_pastes_at_cursor_not_after() {
        let mut buf = test_buffer("Hello World");
        buf.state.cursor = Index2::new(0, 5);
        set_system_clipboard("X");

        buf.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::NONE));

        assert_eq!(buf.text(), "HelloX World");
    }

    #[test]
    fn normal_bracketed_paste_inserts_at_cursor() {
        let mut buf = test_buffer("Hello World");
        buf.state.cursor = Index2::new(0, 5);

        buf.handle_paste("X".to_string());

        assert_eq!(buf.text(), "HelloX World");
    }
}
