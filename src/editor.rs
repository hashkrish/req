use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use edtui::actions::{Paste, SelectInnerBetween, SelectInnerWord};
use edtui::clipboard::{Clipboard, ClipboardTrait, InternalClipboard};
use edtui::{EditorEventHandler, EditorMode, EditorState, Index2, Lines};

/// A file-backed edtui buffer: vim editing plus load/save and a modified flag.
pub struct EditorBuffer {
    pub state: EditorState,
    pub path: PathBuf,
    handler: EditorEventHandler,
    /// Shared handle to the clipboard edtui yanks into; edtui keeps its own
    /// copy private, and `p`/`P` need to read it.
    clip: Clipboard,
    yank: Yank,
    jumps: JumpList,
    /// The previous key was a bare `g`, so a `g` now completes `gg`.
    after_g: bool,
    /// Cursor when `/` was pressed; edtui moves it while the pattern is typed.
    search_origin: Index2,
    saved_hash: u64,
    modified: bool,
}

/// Progress of a `y{motion}` / `yi{object}` typed in normal mode. edtui only
/// knows `yy`, so the wrapper runs the yank operator itself.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Yank {
    Idle,
    Op,
    Inner,
}

/// Vim's jump list for `ctrl-o` / `ctrl-i`, with neovim's `jumpoptions=stack`
/// behavior: a new jump after going back drops the forward entries.
#[derive(Default)]
struct JumpList {
    entries: Vec<Index2>,
    /// Position in `entries`; equal to its length when not browsing back.
    idx: usize,
}

const MAX_JUMPS: usize = 100;

impl JumpList {
    /// Remember `from` as the place a jump left. Vim keeps one entry per line.
    fn push(&mut self, from: Index2) {
        self.entries.truncate(self.idx);
        self.entries.retain(|p| p.row != from.row);
        self.entries.push(from);
        if self.entries.len() > MAX_JUMPS {
            self.entries.remove(0);
        }
        self.idx = self.entries.len();
    }

    fn back(&mut self, current: Index2) -> Option<Index2> {
        if self.idx == self.entries.len() {
            // Leaving the tip: record it so ctrl-i can come back here.
            self.push(current);
            if self.entries.len() < 2 {
                return None;
            }
            self.idx = self.entries.len() - 1;
        }
        self.idx = self.idx.checked_sub(1)?;
        Some(self.entries[self.idx])
    }

    fn forward(&mut self) -> Option<Index2> {
        let next = self.idx + 1;
        let pos = *self.entries.get(next)?;
        self.idx = next;
        Some(pos)
    }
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
        let clip = Clipboard::default();
        state.set_clipboard(clip.clone());
        state.set_highlights(crate::ui::highlight::http_highlights(&text));
        let saved_hash = hash_str(&text);
        Ok(Self {
            state,
            path,
            handler: EditorEventHandler::default(),
            clip,
            yank: Yank::Idle,
            jumps: JumpList::default(),
            after_g: false,
            search_origin: Index2::default(),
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
        let jump_from = self.jump_origin(key);
        if self.state.mode == EditorMode::Normal && self.normal_key(key) {
            self.refresh_modified();
            return;
        }
        // Vim returns the cursor to the start of a visual yank; edtui leaves
        // it at the end, which shifts where the next `p` lands.
        let yank_start = match (self.state.mode, key.code, &self.state.selection) {
            (EditorMode::Visual, KeyCode::Char('y'), Some(sel)) if key.modifiers.is_empty() => {
                Some(sel.start())
            }
            _ => None,
        };
        let key = search_key(self.state.mode, key);
        self.handler.on_key_event(key, &mut self.state);
        if let Some(start) = yank_start {
            self.state.cursor = start;
        }
        // Compared with the origin, not the pre-key cursor: a search has
        // already moved the cursor by the time Enter confirms it.
        if let Some(from) = jump_from
            && self.state.cursor.row != from.row
        {
            self.jumps.push(from);
        }
        self.refresh_modified();
    }

    /// Where a jump would leave from if `key` is one of edtui's jump motions
    /// (`G`, `gg`, `n`, `N`, a confirmed `/` search), else `None`.
    fn jump_origin(&mut self, key: KeyEvent) -> Option<Index2> {
        let plain = matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT);
        let after_g = std::mem::take(&mut self.after_g);
        match (self.state.mode, key.code) {
            (EditorMode::Normal, KeyCode::Char('/')) if plain => {
                self.search_origin = self.state.cursor;
                None
            }
            (EditorMode::Search, KeyCode::Enter) => Some(self.search_origin),
            (EditorMode::Normal, KeyCode::Char('G' | 'n' | 'N')) if plain => {
                Some(self.state.cursor)
            }
            (EditorMode::Normal, KeyCode::Char('g')) if plain => {
                self.after_g = !after_g;
                after_g.then_some(self.state.cursor)
            }
            _ => None,
        }
    }

    /// `ctrl-o`: back to where the last jump left from.
    pub fn jump_back(&mut self) {
        if let Some(pos) = self.jumps.back(self.state.cursor) {
            self.go_to(pos);
        }
    }

    /// `ctrl-i`: forward again after `ctrl-o`.
    pub fn jump_forward(&mut self) {
        if let Some(pos) = self.jumps.forward() {
            self.go_to(pos);
        }
    }

    /// Move to `pos`, clamped: lines may have been deleted since it was saved.
    fn go_to(&mut self, pos: Index2) {
        let row = pos.row.min(self.state.lines.len().saturating_sub(1));
        let len = self.state.lines.len_col(row).unwrap_or(0);
        self.state.cursor = Index2::new(row, pos.col.min(len.saturating_sub(1)));
    }

    /// Normal-mode keys edtui gets wrong or lacks. Returns whether the key
    /// was consumed. edtui's `p` misplaces linewise text on the last line
    /// and it has no `P`; its only yank operator is `yy`.
    fn normal_key(&mut self, key: KeyEvent) -> bool {
        let ch = match key.code {
            KeyCode::Char(c)
                if matches!(key.modifiers, KeyModifiers::NONE | KeyModifiers::SHIFT) =>
            {
                Some(c)
            }
            _ => None,
        };
        // Any key ends a pending operator; unknown motions cancel it, like vim.
        match std::mem::replace(&mut self.yank, Yank::Idle) {
            Yank::Op => match ch {
                Some('y') => {
                    let y = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
                    self.handler.on_key_event(y, &mut self.state);
                    self.handler.on_key_event(y, &mut self.state);
                }
                Some('i') => self.yank = Yank::Inner,
                Some(m) => self.yank_motion(m),
                None => {}
            },
            Yank::Inner => {
                if let Some(obj) = ch {
                    self.yank_inner(obj);
                }
            }
            Yank::Idle => match ch {
                Some('y') => self.yank = Yank::Op,
                Some('p') => self.put(true),
                Some('P') => self.put(false),
                _ => return false,
            },
        }
        true
    }

    fn rows(&self) -> Vec<Vec<char>> {
        self.text()
            .split('\n')
            .map(|l| l.chars().collect())
            .collect()
    }

    /// `y` + `w e b $ 0 ^`, within the cursor line. Vim leaves the cursor at
    /// the start of the yanked text.
    fn yank_motion(&mut self, motion: char) {
        let rows = self.rows();
        let row = self.state.cursor.row.min(rows.len().saturating_sub(1));
        let Some(line) = rows.get(row) else {
            return;
        };
        if let Some((start, end)) = motion_range(line, self.state.cursor.col, motion) {
            if start < end {
                self.clip.set_text(line[start..end].iter().collect());
            }
            self.state.cursor = Index2::new(row, start);
        }
    }

    /// `yi` + an object, reusing edtui's visual-mode text object selection.
    fn yank_inner(&mut self, obj: char) {
        let delims = match obj {
            'w' => None,
            '"' | '\'' | '`' => Some((obj, obj)),
            '(' | ')' | 'b' => Some(('(', ')')),
            '[' | ']' => Some(('[', ']')),
            '{' | '}' | 'B' => Some(('{', '}')),
            _ => return,
        };
        match delims {
            None => self.state.execute(SelectInnerWord),
            Some((open, close)) => self.state.execute(SelectInnerBetween::new(open, close)),
        }
        if let Some(sel) = self.state.selection.take() {
            self.clip
                .set_text(String::from(sel.copy_from(&self.state.lines)));
            self.state.cursor = sel.start();
        }
        self.state.mode = EditorMode::Normal;
    }

    /// Vim `p` (`after`) / `P`: put the clipboard after or before the cursor.
    fn put(&mut self, after: bool) {
        let text = self.clip.get_text();
        if text.is_empty() {
            return;
        }
        let (rows, cursor) = put_text(self.rows(), self.state.cursor, &text, after);
        self.apply(rows, cursor);
    }

    /// Replace the buffer with `rows` as one undoable edit.
    fn apply(&mut self, rows: Vec<Vec<char>>, cursor: Index2) {
        // edtui's undo snapshot is private; its Paste action takes one before
        // editing, so run it against a throwaway clipboard, then overwrite.
        // (Paste returns before snapshotting when the clipboard is empty.)
        let mut scratch = InternalClipboard::default();
        scratch.set_text(" ".into());
        self.state.set_clipboard(scratch);
        self.state.execute(Paste);
        self.state.set_clipboard(self.clip.clone());
        let joined: Vec<String> = rows.iter().map(|r| r.iter().collect()).collect();
        self.state.lines = Lines::from(joined.join("\n").as_str());
        self.state.cursor = cursor;
        self.refresh_modified();
    }

    /// Terminal (bracketed) paste inserts the text literally at the cursor,
    /// as vim does; edtui would treat it like `p` and land one char late.
    pub fn handle_paste(&mut self, text: String) {
        match self.state.mode {
            EditorMode::Normal | EditorMode::Insert => {
                let (rows, end) = insert_chars(self.rows(), self.state.cursor, &text);
                let cursor = if self.state.mode == EditorMode::Insert {
                    end
                } else {
                    Index2::new(end.row, end.col.saturating_sub(1))
                };
                self.apply(rows, cursor);
            }
            _ => {
                self.handler.on_paste_event(text, &mut self.state);
                self.refresh_modified();
            }
        }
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

    /// Move the cursor to the start of a given line (0-based), clamped to the
    /// buffer, recording a jump like vim's section and line motions do.
    pub fn goto_line(&mut self, row: usize) {
        let last = self.state.lines.len().saturating_sub(1);
        let from = self.state.cursor;
        self.state.cursor = Index2::new(row.min(last), 0);
        if self.state.cursor.row != from.row {
            self.jumps.push(from);
        }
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

/// Vim put semantics over a buffer of rows. Text is linewise when it starts
/// with `\n` (edtui's yy/dd/V convention) or ends with one (lines copied
/// from outside); otherwise it is inserted inside the current line.
fn put_text(
    mut rows: Vec<Vec<char>>,
    cursor: Index2,
    text: &str,
    after: bool,
) -> (Vec<Vec<char>>, Index2) {
    let text = normalize_newlines(text);
    if rows.is_empty() {
        rows.push(Vec::new());
    }
    let row = cursor.row.min(rows.len() - 1);

    let linewise = text.strip_prefix('\n').or_else(|| text.strip_suffix('\n'));
    if let Some(body) = linewise {
        let at = if after { row + 1 } else { row };
        let new: Vec<Vec<char>> = body.split('\n').map(|l| l.chars().collect()).collect();
        let first_non_blank = new[0].iter().take_while(|c| c.is_whitespace()).count();
        rows.splice(at..at, new);
        return (rows, Index2::new(at, first_non_blank));
    }

    let line = &rows[row];
    let col = if after && !line.is_empty() {
        cursor.col + 1
    } else {
        cursor.col
    }
    .min(line.len());
    let (rows, end) = insert_chars(rows, Index2::new(row, col), &text);
    // Vim leaves the cursor on the last char of a one-line put, and on the
    // first char of a multi-line one.
    let cursor = if end.row == row {
        Index2::new(row, end.col.saturating_sub(1))
    } else {
        Index2::new(row, col)
    };
    (rows, cursor)
}

/// Insert `text` before column `at.col`; returns the rows and the position
/// just past the inserted text.
fn insert_chars(mut rows: Vec<Vec<char>>, at: Index2, text: &str) -> (Vec<Vec<char>>, Index2) {
    if rows.is_empty() {
        rows.push(Vec::new());
    }
    let row = at.row.min(rows.len() - 1);
    let col = at.col.min(rows[row].len());
    let tail = rows[row].split_off(col);
    let mut end = Index2::new(row, col);
    for (i, seg) in normalize_newlines(text).split('\n').enumerate() {
        if i > 0 {
            end = Index2::new(end.row + 1, 0);
            rows.insert(end.row, Vec::new());
        }
        rows[end.row].extend(seg.chars());
        end.col += seg.chars().count();
    }
    rows[end.row].extend(tail);
    (rows, end)
}

/// Terminals deliver pasted line breaks as `\r` or `\r\n`.
fn normalize_newlines(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Vim character classes for word motions.
fn char_class(c: char) -> u8 {
    if c.is_whitespace() {
        0
    } else if c.is_alphanumeric() || c == '_' {
        1
    } else {
        2
    }
}

/// Half-open column range a yank with `motion` covers on `line`, or `None`
/// for an unsupported motion. Motions stop at the end of the line.
fn motion_range(line: &[char], col: usize, motion: char) -> Option<(usize, usize)> {
    let len = line.len();
    if len == 0 {
        return Some((0, 0));
    }
    let col = col.min(len - 1);
    let class = |i: usize| char_class(line[i]);
    match motion {
        'w' => {
            let mut end = col;
            let k = class(col);
            if k != 0 {
                while end < len && class(end) == k {
                    end += 1;
                }
            }
            while end < len && class(end) == 0 {
                end += 1;
            }
            Some((col, end))
        }
        'e' => {
            let mut end = col + 1;
            while end < len && class(end) == 0 {
                end += 1;
            }
            if end >= len {
                return Some((col, len));
            }
            let k = class(end);
            while end + 1 < len && class(end + 1) == k {
                end += 1;
            }
            Some((col, end + 1))
        }
        'b' => {
            let mut start = col;
            while start > 0 && class(start - 1) == 0 {
                start -= 1;
            }
            if start > 0 {
                let k = class(start - 1);
                while start > 0 && class(start - 1) == k {
                    start -= 1;
                }
            }
            Some((start, col))
        }
        '$' => Some((col, len)),
        '0' => Some((0, col)),
        '^' => {
            let first = line.iter().take_while(|c| c.is_whitespace()).count();
            Some((first.min(col), first.max(col)))
        }
        _ => None,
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
            clip: Clipboard::new(InternalClipboard::default()),
            yank: Yank::Idle,
            jumps: JumpList::default(),
            after_g: false,
            search_origin: Index2::default(),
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

    fn rows(s: &str) -> Vec<Vec<char>> {
        s.split('\n').map(|l| l.chars().collect()).collect()
    }

    fn put(buf: &str, cur: (usize, usize), text: &str, after: bool) -> (String, (usize, usize)) {
        let (r, c) = put_text(rows(buf), Index2::new(cur.0, cur.1), text, after);
        let s: Vec<String> = r.iter().map(|l| l.iter().collect()).collect();
        (s.join("\n"), (c.row, c.col))
    }

    #[test]
    fn put_charwise() {
        assert_eq!(put("abcd", (0, 1), "XY", true), ("abXYcd".into(), (0, 3)));
        assert_eq!(put("abcd", (0, 1), "XY", false), ("aXYbcd".into(), (0, 2)));
        assert_eq!(put("abcd", (0, 0), "XY", false), ("XYabcd".into(), (0, 1)));
        assert_eq!(put("abcd", (0, 3), "XY", true), ("abcdXY".into(), (0, 5)));
        assert_eq!(put("", (0, 0), "XY", true), ("XY".into(), (0, 1)));
    }

    #[test]
    fn put_charwise_multiline() {
        assert_eq!(
            put("abcd", (0, 1), "X\nY", true),
            ("abX\nYcd".into(), (0, 2))
        );
    }

    #[test]
    fn put_linewise() {
        // edtui yy register shape
        assert_eq!(
            put("a\nb", (1, 0), "\nNEW", true),
            ("a\nb\nNEW".into(), (2, 0))
        );
        assert_eq!(
            put("a\nb", (0, 0), "\nNEW", false),
            ("NEW\na\nb".into(), (0, 0))
        );
        // externally copied lines end with a newline
        assert_eq!(
            put("a\nb", (0, 0), "  x\ny\n", true),
            ("a\n  x\ny\nb".into(), (1, 2))
        );
        assert_eq!(put("a", (0, 0), "\r\nx", true), ("a\nx".into(), (1, 0)));
    }

    #[test]
    fn visual_yank_returns_to_start() {
        let mut buf = EditorBuffer {
            state: EditorState::new(Lines::from("abcd")),
            path: PathBuf::new(),
            handler: EditorEventHandler::default(),
            clip: Clipboard::new(InternalClipboard::default()),
            yank: Yank::Idle,
            jumps: JumpList::default(),
            after_g: false,
            search_origin: Index2::default(),
            saved_hash: 0,
            modified: false,
        };
        buf.state.set_clipboard(buf.clip.clone());
        for c in ['l', 'v', 'l', 'y', 'p'] {
            buf.handle_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        }
        assert_eq!(buf.text(), "abbccd");
    }

    #[test]
    fn put_is_undoable() {
        let mut buf = EditorBuffer {
            state: EditorState::new(Lines::from("ab")),
            path: PathBuf::new(),
            handler: EditorEventHandler::default(),
            clip: Clipboard::new(InternalClipboard::default()),
            yank: Yank::Idle,
            jumps: JumpList::default(),
            after_g: false,
            search_origin: Index2::default(),
            saved_hash: 0,
            modified: false,
        };
        buf.state.set_clipboard(buf.clip.clone());
        buf.clip.set_text("X".into());
        buf.handle_key(KeyEvent::new(KeyCode::Char('P'), KeyModifiers::SHIFT));
        assert_eq!(buf.text(), "Xab");
        buf.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
        assert_eq!(buf.text(), "ab");
        assert_eq!(buf.clip.get_text(), "X");
    }

    fn buffer(text: &str) -> EditorBuffer {
        let mut buf = EditorBuffer {
            state: EditorState::new(Lines::from(text)),
            path: PathBuf::new(),
            handler: EditorEventHandler::default(),
            clip: Clipboard::new(InternalClipboard::default()),
            yank: Yank::Idle,
            jumps: JumpList::default(),
            after_g: false,
            search_origin: Index2::default(),
            saved_hash: 0,
            modified: false,
        };
        buf.state.set_clipboard(buf.clip.clone());
        buf
    }

    /// Type `keys` like a terminal would: uppercase arrives with SHIFT.
    fn keys(buf: &mut EditorBuffer, keys: &str) {
        for c in keys.chars() {
            let mods = if c.is_uppercase() {
                KeyModifiers::SHIFT
            } else {
                KeyModifiers::NONE
            };
            buf.handle_key(KeyEvent::new(KeyCode::Char(c), mods));
        }
    }

    #[test]
    fn motion_ranges() {
        let line: Vec<char> = "GET /api/users  x".chars().collect();
        assert_eq!(motion_range(&line, 0, 'w'), Some((0, 4)));
        assert_eq!(motion_range(&line, 4, 'w'), Some((4, 5)));
        assert_eq!(motion_range(&line, 0, 'e'), Some((0, 3)));
        assert_eq!(motion_range(&line, 2, 'e'), Some((2, 5)));
        assert_eq!(motion_range(&line, 7, 'b'), Some((5, 7)));
        assert_eq!(motion_range(&line, 16, 'w'), Some((16, 17)));
        assert_eq!(motion_range(&line, 5, '$'), Some((5, 17)));
        assert_eq!(motion_range(&line, 5, '0'), Some((0, 5)));
        assert_eq!(motion_range(&line, 5, 'q'), None);
    }

    #[test]
    fn yank_operators() {
        let mut buf = buffer("GET /api/users \"a b\" (x y)");
        keys(&mut buf, "wwyiw");
        assert_eq!(buf.clip.get_text(), "api");
        assert_eq!(buf.cursor(), Index2::new(0, 5));
        keys(&mut buf, "0yw");
        assert_eq!(buf.clip.get_text(), "GET ");
        keys(&mut buf, "$yb");
        assert_eq!(buf.clip.get_text(), "y");
        keys(&mut buf, "$hhhhhhhyi\"");
        assert_eq!(buf.clip.get_text(), "a b");
        keys(&mut buf, "$hyi(");
        assert_eq!(buf.clip.get_text(), "x y");
        assert_eq!(buf.mode(), EditorMode::Normal);
        assert_eq!(buf.text(), "GET /api/users \"a b\" (x y)");
    }

    #[test]
    fn yy_still_reaches_edtui() {
        let mut buf = buffer("a\nb");
        keys(&mut buf, "yyjp");
        assert_eq!(buf.text(), "a\nb\na");
    }

    #[test]
    fn terminal_paste_inserts_at_cursor() {
        let mut buf = buffer("abcd");
        keys(&mut buf, "l");
        buf.handle_paste("XY".into());
        assert_eq!(buf.text(), "aXYbcd");
        assert_eq!(buf.cursor(), Index2::new(0, 2));

        let mut buf = buffer("abcd");
        keys(&mut buf, "li");
        buf.handle_paste("X\rY".into());
        assert_eq!(buf.text(), "aX\nYbcd");
        assert_eq!(buf.cursor(), Index2::new(1, 1));
        buf.state.mode = EditorMode::Normal;
        keys(&mut buf, "u");
        assert_eq!(buf.text(), "abcd");
    }

    #[test]
    fn jump_list_back_and_forward() {
        let mut buf = buffer("a\nb\nc\nd\ne");
        keys(&mut buf, "G"); // 0 -> 4
        buf.goto_line(2); // 4 -> 2
        buf.jump_back();
        assert_eq!(buf.cursor().row, 4);
        buf.jump_back();
        assert_eq!(buf.cursor().row, 0);
        buf.jump_back();
        assert_eq!(buf.cursor().row, 0);
        buf.jump_forward();
        assert_eq!(buf.cursor().row, 4);
        buf.jump_forward();
        assert_eq!(buf.cursor().row, 2);
        buf.jump_forward();
        assert_eq!(buf.cursor().row, 2);
    }

    #[test]
    fn jumps_record_gg_and_search_but_not_j() {
        let mut buf = buffer("a\nb\nc\nzz");
        keys(&mut buf, "jj"); // plain motions are not jumps
        buf.jump_back();
        buf.jump_back();
        assert_eq!(buf.cursor().row, 2);
        keys(&mut buf, "gg"); // 2 -> 0
        keys(&mut buf, "/zz");
        buf.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)); // 0 -> 3
        assert_eq!(buf.cursor().row, 3);
        buf.jump_back();
        assert_eq!(buf.cursor().row, 0);
        buf.jump_back();
        assert_eq!(buf.cursor().row, 2);
    }

    #[test]
    fn new_jump_drops_forward_entries() {
        let mut buf = buffer("a\nb\nc\nd");
        buf.goto_line(3);
        buf.jump_back(); // at 0, forward holds 3
        buf.goto_line(1);
        buf.jump_forward();
        assert_eq!(buf.cursor().row, 1);
        buf.jump_back();
        assert_eq!(buf.cursor().row, 0);
    }

    #[test]
    fn jump_back_clamps_to_shorter_buffer() {
        let mut buf = buffer("a\nb\nlong line");
        buf.goto_line(2);
        keys(&mut buf, "$");
        buf.goto_line(0);
        keys(&mut buf, "jdddd");
        buf.jump_back();
        assert_eq!(buf.cursor(), Index2::new(0, 0));
    }

    #[test]
    fn shift_kept_outside_search() {
        let key = KeyEvent::new(KeyCode::Char('G'), KeyModifiers::SHIFT);
        assert_eq!(search_key(EditorMode::Normal, key), key);
    }
}
