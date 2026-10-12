use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use edtui::EditorMode;
use ratatui::DefaultTerminal;
use tokio::runtime::Handle;

use crate::client::{self, PreparedRequest, ResponseData};
use crate::config::Config;
use crate::curl;
use crate::editor::EditorBuffer;
use crate::env::{EnvState, Environments, load_dotenv};
use crate::history::{self, History};
use crate::parser::{self, Body};
use crate::response::ResponseView;
use crate::ui;
use crate::ui::picker::{Picker, PickerAction};
use crate::ui::tree::{Sidebar, TreeEntry};
use crate::vars::{CaptureStore, VarContext};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Editor,
    Response,
    Tree,
}

/// Transient message shown in the command-line row.
pub struct StatusMsg {
    pub text: String,
    pub is_error: bool,
}

impl StatusMsg {
    pub fn info(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }
    pub fn error(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

/// State of the `:` command line while it is open. `cursor` is a char
/// index, not a byte offset, so non-ASCII input edits without panicking.
#[derive(Default)]
pub struct CommandLine {
    pub input: String,
    pub cursor: usize,
}

impl CommandLine {
    fn byte(&self, char_idx: usize) -> usize {
        self.input
            .char_indices()
            .nth(char_idx)
            .map_or(self.input.len(), |(b, _)| b)
    }

    fn len(&self) -> usize {
        self.input.chars().count()
    }

    fn insert(&mut self, c: char) {
        let at = self.byte(self.cursor);
        self.input.insert(at, c);
        self.cursor += 1;
    }

    /// Delete the chars between `from` and the cursor, leaving it at `from`.
    fn delete_back_to(&mut self, from: usize) {
        let range = self.byte(from)..self.byte(self.cursor);
        self.input.replace_range(range, "");
        self.cursor = from;
    }

    fn backspace(&mut self) {
        if self.cursor > 0 {
            self.delete_back_to(self.cursor - 1);
        }
    }

    fn delete_forward(&mut self) {
        if self.cursor < self.len() {
            self.cursor += 1;
            self.backspace();
        }
    }

    /// Readline `ctrl-w`: spaces before the cursor, then the word before them.
    fn delete_word(&mut self) {
        let chars: Vec<char> = self.input.chars().collect();
        let mut from = self.cursor;
        while from > 0 && chars[from - 1].is_whitespace() {
            from -= 1;
        }
        while from > 0 && !chars[from - 1].is_whitespace() {
            from -= 1;
        }
        self.delete_back_to(from);
    }

    fn kill_to_end(&mut self) {
        let at = self.byte(self.cursor);
        self.input.truncate(at);
    }
}

/// Completion messages from background request tasks.
enum AppEvent {
    RequestDone {
        seq: u64,
        result: Result<ResponseData>,
    },
}

pub struct InFlight {
    seq: u64,
    pub label: String,
    pub started: Instant,
    handle: tokio::task::JoinHandle<()>,
    /// `# @name` of the request, for storing the response for chaining.
    capture_name: Option<String>,
    /// What was actually sent — recorded into history on completion.
    prepared: PreparedRequest,
}

pub struct App {
    pub buffer: EditorBuffer,
    pub focus: Focus,
    pub command: Option<CommandLine>,
    pub status: Option<StatusMsg>,
    pub response: Option<ResponseView>,
    pub in_flight: Option<InFlight>,
    pub env_name: Option<String>,
    pub picker: Option<Picker>,
    pub sidebar: Option<Sidebar>,
    /// Entries backing an open history picker, newest first.
    history_items: Vec<history::Entry>,
    /// Buffer lines backing an open request picker, one per request.
    request_lines: Vec<usize>,
    history: Option<History>,
    /// First key of a two-key normal-mode chord (g, ], [, y) awaiting its second key.
    pub pending: Option<char>,
    envs: Environments,
    env_state: Option<EnvState>,
    dotenv: std::collections::HashMap<String, String>,
    captures: CaptureStore,
    project_dir: PathBuf,
    config: Config,
    cookie_jar: std::sync::Arc<reqwest::cookie::Jar>,
    rt: Option<Handle>,
    events_tx: Sender<AppEvent>,
    events_rx: Receiver<AppEvent>,
    next_seq: u64,
    should_quit: bool,
}

impl App {
    pub fn new(file: PathBuf, env: Option<String>) -> Result<Self> {
        let (events_tx, events_rx) = channel();
        let buffer = EditorBuffer::open(file)?;

        let project_dir = buffer
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from("."));
        let envs = Environments::load(&project_dir);
        let env_state = EnvState::new();
        let (config, config_warnings) = Config::load(&project_dir);

        let mut status = config_warnings
            .first()
            .map(|w| StatusMsg::error(format!("config: {w}")));
        let env_name = match env {
            Some(e) if envs.contains(&e) => Some(e),
            Some(e) => {
                status = Some(StatusMsg::error(format!(
                    "environment '{e}' not found in {}",
                    crate::env::ENV_FILE
                )));
                None
            }
            None => {
                // Yesterday's env, or the only one there is.
                let remembered = env_state
                    .as_ref()
                    .and_then(|s| s.last_env(&project_dir))
                    .filter(|e| envs.contains(e));
                remembered.or_else(|| {
                    let names = envs.names();
                    (names.len() == 1).then(|| names[0].clone())
                })
            }
        };
        let dotenv = load_dotenv(envs.dir.as_deref().unwrap_or(&project_dir));

        Ok(Self {
            buffer,
            focus: Focus::Editor,
            command: None,
            status,
            response: None,
            in_flight: None,
            env_name,
            picker: None,
            sidebar: None,
            history_items: Vec::new(),
            request_lines: Vec::new(),
            history: History::for_project(&project_dir),
            pending: None,
            envs,
            env_state,
            dotenv,
            captures: CaptureStore::default(),
            project_dir,
            config,
            cookie_jar: std::sync::Arc::new(reqwest::cookie::Jar::default()),
            rt: None,
            events_tx,
            events_rx,
            next_seq: 0,
            should_quit: false,
        })
    }

    pub fn project_dir(&self) -> &Path {
        &self.project_dir
    }

    pub fn run(&mut self, terminal: &mut DefaultTerminal, rt: Handle) -> Result<()> {
        self.rt = Some(rt);
        while !self.should_quit {
            terminal.draw(|f| ui::draw(f, self))?;
            if event::poll(Duration::from_millis(80))? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
                    Event::Paste(text) if self.focus == Focus::Editor && self.command.is_none() => {
                        self.buffer.handle_paste(text);
                    }
                    _ => {}
                }
            }
            while let Ok(ev) = self.events_rx.try_recv() {
                self.on_app_event(ev);
            }
        }
        Ok(())
    }

    fn on_app_event(&mut self, ev: AppEvent) {
        match ev {
            AppEvent::RequestDone { seq, result } => {
                let Some(in_flight) = &self.in_flight else {
                    return;
                };
                if in_flight.seq != seq {
                    return; // stale completion from a cancelled request
                }
                let done = self.in_flight.take().unwrap();
                let label = done.label;
                match result {
                    Ok(data) => {
                        if let Some(name) = done.capture_name {
                            self.captures.insert(name, data.clone());
                        }
                        if let Some(history) = &self.history {
                            history.append(&history::Entry::new(
                                &done.prepared,
                                &data,
                                self.env_name.as_deref(),
                            ));
                        }
                        self.status = Some(StatusMsg::info(format!(
                            "{} → {}",
                            label,
                            data.status_summary()
                        )));
                        self.response = Some(ResponseView::new(data, label));
                    }
                    Err(e) => {
                        self.status = Some(StatusMsg::error(format!("{label}: {e:#}")));
                    }
                }
            }
        }
    }

    fn on_key(&mut self, key: KeyEvent) {
        self.status = None;

        if self.picker.is_some() {
            self.on_picker_key(key);
            return;
        }
        if self.command.is_some() {
            self.on_command_key(key);
            return;
        }

        // Esc cancels an in-flight request from anywhere.
        if key.code == KeyCode::Esc
            && let Some(in_flight) = self.in_flight.take()
        {
            in_flight.handle.abort();
            self.status = Some(StatusMsg::info(format!("{} cancelled", in_flight.label)));
            return;
        }

        match self.focus {
            Focus::Editor => self.on_editor_key(key),
            Focus::Response => self.on_response_key(key),
            Focus::Tree => self.on_tree_key(key),
        }
    }

    /// Keys in the editor pane. App-level chords are intercepted in normal
    /// mode; everything else flows through to edtui's vim handler.
    fn on_editor_key(&mut self, key: KeyEvent) {
        if self.buffer.mode() != EditorMode::Normal {
            self.buffer.handle_key(key);
            return;
        }

        if let Some(prefix) = self.pending.take() {
            self.on_editor_chord(prefix, key);
            return;
        }

        match key.code {
            KeyCode::Char(':') => {
                self.command = Some(CommandLine::default());
            }
            // Prefix keys for app chords. They are held back one keystroke;
            // unmatched chords are replayed into edtui (e.g. g,g -> goto top).
            KeyCode::Char(c @ ('g' | ']' | '[' | 'y')) if key.modifiers.is_empty() => {
                self.pending = Some(c);
            }
            KeyCode::Enter => self.send_request_under_cursor(),
            // Terminals without the kitty keyboard protocol send ctrl-i as
            // Tab, so there it cycles focus instead.
            KeyCode::Tab => self.cycle_focus(),
            KeyCode::Char('o') if key.modifiers == KeyModifiers::CONTROL => self.buffer.jump_back(),
            KeyCode::Char('i') if key.modifiers == KeyModifiers::CONTROL => {
                self.buffer.jump_forward()
            }
            _ => self.buffer.handle_key(key),
        }
    }

    /// Second key of a two-key chord that began with `prefix` (editor pane).
    fn on_editor_chord(&mut self, prefix: char, key: KeyEvent) {
        match (prefix, key.code) {
            ('g', KeyCode::Char('e')) => self.open_env_picker(),
            ('g', KeyCode::Char('s')) => self.open_request_picker(),
            ('g', KeyCode::Char('H')) => self.open_history(),
            ('g', KeyCode::Char('t')) => self.toggle_sidebar(),
            (']', KeyCode::Char(']')) => self.goto_request(1),
            ('[', KeyCode::Char('[')) => self.goto_request(-1),
            ('y', KeyCode::Char('c')) => self.copy_as_curl(),
            _ => {
                // Not ours: replay the prefix, then the current key, into edtui.
                self.buffer
                    .handle_key(KeyEvent::new(KeyCode::Char(prefix), KeyModifiers::NONE));
                self.buffer.handle_key(key);
            }
        }
    }

    fn on_response_key(&mut self, key: KeyEvent) {
        let Some(resp) = self.response.as_mut() else {
            self.focus = Focus::Editor;
            return;
        };

        if resp.mode() != EditorMode::Normal {
            resp.handle_key(key);
            return;
        }

        if let Some(prefix) = self.pending.take() {
            match (prefix, key.code) {
                ('g', KeyCode::Char('h')) => resp.toggle_headers(),
                ('g', KeyCode::Char('r')) => resp.toggle_raw(),
                ('g', KeyCode::Char('e')) => self.open_env_picker(),
                ('g', KeyCode::Char('s')) => self.open_request_picker(),
                _ => resp.replay_chord(prefix, key),
            }
            return;
        }

        match key.code {
            KeyCode::Char('q') => {
                self.response = None;
                self.focus = Focus::Editor;
            }
            KeyCode::Tab => self.cycle_focus(),
            KeyCode::Char(':') => {
                self.command = Some(CommandLine::default());
            }
            KeyCode::Char('g') if key.modifiers.is_empty() => self.pending = Some('g'),
            _ => resp.handle_key(key),
        }
    }

    fn on_command_key(&mut self, key: KeyEvent) {
        let Some(cmd) = self.command.as_mut() else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => self.command = None,
            KeyCode::Char('c') if ctrl => self.command = None,
            KeyCode::Enter => {
                let input = self.command.take().map(|c| c.input).unwrap_or_default();
                self.execute_command(input.trim().to_string());
            }
            // Like vim, backspacing an empty command line closes it.
            KeyCode::Backspace if cmd.input.is_empty() => self.command = None,
            KeyCode::Char('h') if ctrl && cmd.input.is_empty() => self.command = None,
            KeyCode::Backspace if ctrl || alt => cmd.delete_word(),
            KeyCode::Char('w') if ctrl => cmd.delete_word(),
            KeyCode::Backspace => cmd.backspace(),
            KeyCode::Char('h') if ctrl => cmd.backspace(),
            KeyCode::Delete => cmd.delete_forward(),
            KeyCode::Char('d') if ctrl => cmd.delete_forward(),
            KeyCode::Char('u') if ctrl => cmd.delete_back_to(0),
            KeyCode::Char('k') if ctrl => cmd.kill_to_end(),
            KeyCode::Left => cmd.cursor = cmd.cursor.saturating_sub(1),
            KeyCode::Char('b') if ctrl => cmd.cursor = cmd.cursor.saturating_sub(1),
            KeyCode::Right => cmd.cursor = (cmd.cursor + 1).min(cmd.len()),
            KeyCode::Char('f') if ctrl => cmd.cursor = (cmd.cursor + 1).min(cmd.len()),
            KeyCode::Home => cmd.cursor = 0,
            KeyCode::Char('a') if ctrl => cmd.cursor = 0,
            KeyCode::End => cmd.cursor = cmd.len(),
            KeyCode::Char('e') if ctrl => cmd.cursor = cmd.len(),
            KeyCode::Char(c) if !ctrl && !alt => cmd.insert(c),
            _ => {}
        }
    }

    fn execute_command(&mut self, input: String) {
        let (name, arg) = match input.split_once(char::is_whitespace) {
            Some((n, a)) => (n, Some(a.trim())),
            None => (input.as_str(), None),
        };
        match name {
            "" => {}
            "w" | "write" => self.write(arg, false),
            "wq" | "x" => self.write(arg, true),
            "q" => self.quit(false),
            "q!" => self.quit(true),
            "send" => self.send_request_under_cursor(),
            "sav" | "saveresponse" => self.save_response(arg),
            "env" => match arg {
                Some(name) => self.set_env(name),
                None => self.open_env_picker(),
            },
            "var" => self.var_command(arg),
            "hist" | "history" => self.open_history(),
            "curl" => self.import_curl(arg),
            "tree" => self.toggle_sidebar(),
            _ => {
                self.status = Some(StatusMsg::error(format!("not a command: {name}")));
            }
        }
    }

    fn write(&mut self, path: Option<&str>, then_quit: bool) {
        let result = match path {
            Some(p) => self.buffer.save_to(Path::new(p)),
            None => self.buffer.save(),
        };
        match result {
            Ok(()) => {
                let text = self.buffer.text();
                self.status = Some(StatusMsg::info(format!(
                    "\"{}\" {}L, {}B written",
                    self.buffer.file_name(),
                    text.lines().count(),
                    text.len(),
                )));
                if then_quit {
                    self.should_quit = true;
                }
            }
            Err(e) => self.status = Some(StatusMsg::error(e.to_string())),
        }
    }

    fn quit(&mut self, force: bool) {
        if self.buffer.is_modified() && !force {
            self.status = Some(StatusMsg::error(
                "no write since last change (:q! to override)",
            ));
        } else {
            self.should_quit = true;
        }
    }

    fn save_response(&mut self, path: Option<&str>) {
        let Some(resp) = &self.response else {
            self.status = Some(StatusMsg::error("no response to save"));
            return;
        };
        let Some(path) = path else {
            self.status = Some(StatusMsg::error("usage: :sav <path>"));
            return;
        };
        // Raw bytes, not the rendered view: what the server actually sent.
        match std::fs::write(path, &resp.data.body) {
            Ok(()) => {
                self.status = Some(StatusMsg::info(format!(
                    "response body ({}) written to {path}",
                    client::format_size(resp.data.body.len())
                )));
            }
            Err(e) => self.status = Some(StatusMsg::error(format!("{path}: {e}"))),
        }
    }

    fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            Focus::Editor if self.response.is_some() => Focus::Response,
            Focus::Editor if self.sidebar.is_some() => Focus::Tree,
            Focus::Response if self.sidebar.is_some() => Focus::Tree,
            _ => Focus::Editor,
        };
    }

    /// Picker keys are fzf-shaped: printable chars filter, arrows and
    /// ctrl-n/p/j/k move, Enter picks, Esc closes.
    fn on_picker_key(&mut self, key: KeyEvent) {
        let Some(picker) = self.picker.as_mut() else {
            return;
        };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            KeyCode::Esc => self.picker = None,
            KeyCode::Char('c') if ctrl => self.picker = None,
            KeyCode::Down => picker.select_next(),
            KeyCode::Up => picker.select_prev(),
            KeyCode::Char('n' | 'j') if ctrl => picker.select_next(),
            KeyCode::Char('p' | 'k') if ctrl => picker.select_prev(),
            KeyCode::Char('w') if ctrl => picker.pop_word(),
            KeyCode::Backspace if ctrl || alt => picker.pop_word(),
            KeyCode::Char('u') if ctrl => picker.clear_filter(),
            KeyCode::Char('h') if ctrl => picker.pop_filter(),
            KeyCode::Backspace => picker.pop_filter(),
            KeyCode::Char('y') if ctrl && matches!(picker.action, PickerAction::History) => {
                let idx = picker.current_index().unwrap_or(usize::MAX);
                if let Some(entry) = self.history_items.get(idx) {
                    let cmd = curl::to_curl(&entry.to_prepared(&self.config));
                    self.picker = None;
                    match copy_to_clipboard(&cmd) {
                        Ok(()) => {
                            self.status =
                                Some(StatusMsg::info(format!("copied: {}", truncate(&cmd, 80))));
                        }
                        Err(e) => self.status = Some(StatusMsg::error(format!("clipboard: {e}"))),
                    }
                }
            }
            KeyCode::Enter => {
                let idx = picker.current_index().unwrap_or(usize::MAX);
                let choice = picker.current().map(str::to_string);
                let picker = self.picker.take().unwrap();
                match picker.action {
                    PickerAction::SelectEnv => {
                        if let Some(choice) = choice {
                            self.set_env(&choice);
                        }
                    }
                    PickerAction::History => {
                        if let Some(entry) = self.history_items.get(idx) {
                            if self.in_flight.is_some() {
                                self.status = Some(StatusMsg::error(
                                    "a request is already in flight (esc cancels)",
                                ));
                            } else {
                                let prepared = entry.to_prepared(&self.config);
                                self.spawn_prepared(prepared, None);
                            }
                        }
                    }
                    PickerAction::GotoRequest => {
                        if let Some(&line) = self.request_lines.get(idx) {
                            self.buffer.goto_line(line);
                            self.focus = Focus::Editor;
                            // ctrl-enter needs the kitty keyboard protocol;
                            // alt-enter is the fallback that works anywhere.
                            if ctrl || alt {
                                self.send_request_under_cursor();
                            }
                        }
                    }
                }
            }
            KeyCode::Char(c) if !ctrl && !alt => picker.push_filter(c),
            _ => {}
        }
    }

    /// `gt`: open+focus the tree; focus it if open but unfocused; close it
    /// when it already has focus.
    fn toggle_sidebar(&mut self) {
        match (&self.sidebar, self.focus) {
            (Some(_), Focus::Tree) => {
                self.sidebar = None;
                self.focus = Focus::Editor;
            }
            (Some(_), _) => self.focus = Focus::Tree,
            (None, _) => {
                self.sidebar = Some(self.build_sidebar());
                self.focus = Focus::Tree;
            }
        }
    }

    fn build_sidebar(&self) -> Sidebar {
        let text = self.buffer.text();
        let file = parser::parse(&text);
        let requests: Vec<(String, usize)> = file
            .requests
            .iter()
            .map(|r| (r.label(), first_content_line(r, &text)))
            .collect();
        Sidebar::build(&self.project_dir, &self.buffer.path, &requests)
    }

    fn on_tree_key(&mut self, key: KeyEvent) {
        let Some(sidebar) = self.sidebar.as_mut() else {
            self.focus = Focus::Editor;
            return;
        };
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => {
                self.sidebar = None;
                self.focus = Focus::Editor;
            }
            KeyCode::Tab => self.focus = Focus::Editor,
            KeyCode::Char('j') | KeyCode::Down => sidebar.select_next(),
            KeyCode::Char('k') | KeyCode::Up => sidebar.select_prev(),
            KeyCode::Enter => {
                enum Pick {
                    File(PathBuf),
                    Line(usize),
                }
                let pick = match sidebar.current() {
                    Some(TreeEntry::File(path)) => Some(Pick::File(path.clone())),
                    Some(TreeEntry::Request { line, .. }) => Some(Pick::Line(*line)),
                    None => None,
                };
                match pick {
                    Some(Pick::File(path)) => self.open_file(path),
                    Some(Pick::Line(line)) => {
                        self.buffer.goto_line(line);
                        self.focus = Focus::Editor;
                    }
                    None => {}
                }
            }
            _ => {}
        }
    }

    fn open_file(&mut self, path: PathBuf) {
        let same = self
            .buffer
            .path
            .canonicalize()
            .ok()
            .zip(path.canonicalize().ok())
            .is_some_and(|(a, b)| a == b);
        if same {
            self.focus = Focus::Editor;
            return;
        }
        if self.buffer.is_modified() {
            self.status = Some(StatusMsg::error("save changes first (:w)"));
            return;
        }
        match EditorBuffer::open(path) {
            Ok(buffer) => {
                self.buffer = buffer;
                self.focus = Focus::Editor;
                self.sidebar = Some(self.build_sidebar());
            }
            Err(e) => self.status = Some(StatusMsg::error(format!("{e:#}"))),
        }
    }

    fn open_env_picker(&mut self) {
        let names = self.envs.names();
        if names.is_empty() {
            self.status = Some(StatusMsg::error(format!(
                "no environments ({} not found)",
                crate::env::ENV_FILE
            )));
            return;
        }
        let mut picker = Picker::new("environment", names, PickerAction::SelectEnv);
        if let Some(current) = &self.env_name {
            picker.select_item(current);
        }
        self.picker = Some(picker);
    }

    /// `gs`: fuzzy-pick a request from the buffer and send it.
    fn open_request_picker(&mut self) {
        let text = self.buffer.text();
        let file = parser::parse(&text);
        if file.requests.is_empty() {
            self.status = Some(StatusMsg::error("no requests in buffer"));
            return;
        }
        self.request_lines = file
            .requests
            .iter()
            .map(|r| first_content_line(r, &text))
            .collect();
        let items = file.requests.iter().map(|r| r.label()).collect();
        self.picker = Some(Picker::new(
            "go to request (ctrl/alt-enter sends)",
            items,
            PickerAction::GotoRequest,
        ));
    }

    fn set_env(&mut self, name: &str) {
        if !self.envs.contains(name) {
            self.status = Some(StatusMsg::error(format!(
                "no environment '{name}' (have: {})",
                self.envs.names().join(", ")
            )));
            return;
        }
        self.env_name = Some(name.to_string());
        if let Some(state) = &self.env_state {
            state.save_last_env(&self.project_dir, name);
        }
        self.status = Some(StatusMsg::info(format!("environment: {name}")));
    }

    /// `:var name` shows the value resolved for the active environment;
    /// `:var name value` writes it into that environment's block in
    /// http-client.env.json and reloads, so the next send uses it.
    fn var_command(&mut self, arg: Option<&str>) {
        let Some(arg) = arg.filter(|a| !a.is_empty()) else {
            self.status = Some(StatusMsg::error("usage: :var name [value]"));
            return;
        };
        let Some(env) = self.env_name.clone() else {
            self.status = Some(StatusMsg::error("no active environment (ge to pick)"));
            return;
        };
        let (name, value) = match arg.split_once(char::is_whitespace) {
            Some((n, v)) => (n, Some(v.trim())),
            None => (arg, None),
        };
        let Some(value) = value else {
            self.status = Some(match self.envs.resolved(Some(&env)).get(name) {
                Some(v) => {
                    let shown = v.as_str().map_or_else(|| v.to_string(), str::to_string);
                    StatusMsg::info(format!("{name} = {shown}"))
                }
                None => StatusMsg::error(format!("'{name}' not set in {env}")),
            });
            return;
        };
        match self.envs.set_var(&env, name, value) {
            Ok(()) => {
                self.envs = Environments::load(&self.project_dir);
                // The .user overlay wins at load time; say so instead of
                // letting the send silently use a different value.
                let live = self.envs.resolved(Some(&env));
                let msg = if live.get(name).and_then(|v| v.as_str()) == Some(value) {
                    format!("{name} set in {env}")
                } else {
                    format!(
                        "{name} set in {env} (shadowed by {})",
                        crate::env::USER_ENV_FILE
                    )
                };
                self.status = Some(StatusMsg::info(msg));
            }
            Err(e) => self.status = Some(StatusMsg::error(format!("{e:#}"))),
        }
    }

    /// Move the cursor to the next (+1) or previous (-1) request block.
    fn goto_request(&mut self, direction: isize) {
        let file = parser::parse(&self.buffer.text());
        if file.requests.is_empty() {
            return;
        }
        let row = self.buffer.cursor().row;
        let target = if direction > 0 {
            file.requests.iter().find(|r| *r.lines.start() > row)
        } else {
            file.requests.iter().rev().find(|r| *r.lines.end() < row)
        };
        if let Some(req) = target {
            // Land on the request line itself, past separator/comments.
            let line = first_content_line(req, &self.buffer.text());
            self.buffer.goto_line(line);
        }
    }

    fn send_request_under_cursor(&mut self) {
        if self.in_flight.is_some() {
            self.status = Some(StatusMsg::error(
                "a request is already in flight (esc cancels)",
            ));
            return;
        }
        match self.prepare_under_cursor() {
            Ok((prepared, capture_name)) => self.spawn_prepared(prepared, capture_name),
            Err(e) => self.status = Some(StatusMsg::error(format!("{e:#}"))),
        }
    }

    /// Fire a prepared request on the runtime and track it as in flight.
    fn spawn_prepared(&mut self, prepared: PreparedRequest, capture_name: Option<String>) {
        let Some(rt) = &self.rt else { return };
        let seq = self.next_seq;
        self.next_seq += 1;
        let label = prepared.label.clone();
        let tx = self.events_tx.clone();
        let jar = prepared.use_cookie_jar.then(|| self.cookie_jar.clone());
        let task_req = prepared.clone();
        let handle = rt.spawn(async move {
            let result = client::execute(task_req, jar).await;
            let _ = tx.send(AppEvent::RequestDone { seq, result });
        });
        self.in_flight = Some(InFlight {
            seq,
            label,
            started: Instant::now(),
            handle,
            capture_name,
            prepared,
        });
    }

    /// Resolve the request under the cursor into a sendable request plus its
    /// `# @name` (for capture), without sending it.
    fn prepare_under_cursor(&self) -> anyhow::Result<(PreparedRequest, Option<String>)> {
        let text = self.buffer.text();
        let file = parser::parse(&text);
        let row = self.buffer.cursor().row;
        let def = parser::request_at(&file, row)
            .ok_or_else(|| anyhow::anyhow!("no request under cursor"))?;

        let env_vars = self.envs.resolved(self.env_name.as_deref());
        // --var overrides are a headless-send affair; the TUI has none.
        let no_cli_vars = std::collections::HashMap::new();
        let ctx = VarContext {
            cli_vars: &no_cli_vars,
            file_vars: &file.variables,
            env_vars: &env_vars,
            captures: &self.captures,
            dotenv: &self.dotenv,
        };
        let mut def = def.clone();
        def.url = ctx.substitute(&def.url)?;
        for (k, v) in def.headers.iter_mut() {
            *k = ctx.substitute(k)?;
            *v = ctx.substitute(v)?;
        }
        if let Some(Body::Inline(b)) = &mut def.body {
            *b = ctx.substitute(b)?;
        }
        let base_dir = self
            .buffer
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."))
            .to_path_buf();
        let prepared = client::prepare(&def, &base_dir, &self.config)?;
        Ok((prepared, def.directives.name.clone()))
    }

    fn copy_as_curl(&mut self) {
        match self.prepare_under_cursor() {
            Ok((prepared, _)) => {
                let cmd = curl::to_curl(&prepared);
                match copy_to_clipboard(&cmd) {
                    Ok(()) => {
                        self.status =
                            Some(StatusMsg::info(format!("copied: {}", truncate(&cmd, 80))));
                    }
                    Err(e) => self.status = Some(StatusMsg::error(format!("clipboard: {e}"))),
                }
            }
            Err(e) => self.status = Some(StatusMsg::error(format!("{e:#}"))),
        }
    }

    fn import_curl(&mut self, command: Option<&str>) {
        let Some(command) = command else {
            self.status = Some(StatusMsg::error("usage: :curl <curl command>"));
            return;
        };
        match curl::from_curl(command) {
            Ok(block) => {
                let title = format!("\n### imported\n{block}");
                self.buffer.append_block(&title);
                self.status = Some(StatusMsg::info("request imported from curl"));
            }
            Err(e) => self.status = Some(StatusMsg::error(format!("{e:#}"))),
        }
    }

    fn open_history(&mut self) {
        let Some(history) = &self.history else {
            self.status = Some(StatusMsg::error("history unavailable (no data dir)"));
            return;
        };
        self.history_items = history.load();
        if self.history_items.is_empty() {
            self.status = Some(StatusMsg::info("history is empty"));
            return;
        }
        let items = self.history_items.iter().map(|e| e.summary()).collect();
        self.picker = Some(Picker::new(
            "history · enter: re-run · y: copy as curl",
            items,
            PickerAction::History,
        ));
    }
}

fn copy_to_clipboard(text: &str) -> anyhow::Result<()> {
    let mut clipboard = arboard::Clipboard::new()?;
    clipboard.set_text(text.to_string())?;
    Ok(())
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let cut: String = s.chars().take(max).collect();
        format!("{cut}…")
    }
}

/// First line of the actual request (method/url), skipping separator and comments.
fn first_content_line(req: &crate::parser::RequestDef, text: &str) -> usize {
    let lines: Vec<&str> = text.lines().collect();
    for i in req.lines.clone() {
        let Some(line) = lines.get(i) else { break };
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') || t.starts_with("//") || t.starts_with('@') {
            continue;
        }
        return i;
    }
    *req.lines.start()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(input: &str, cursor: usize) -> CommandLine {
        CommandLine {
            input: input.to_string(),
            cursor,
        }
    }

    #[test]
    fn command_line_edits_by_char() {
        let mut c = line("var név", 7);
        c.backspace();
        assert_eq!((c.input.as_str(), c.cursor), ("var né", 6));
        c.cursor = 5;
        c.insert('ü');
        assert_eq!((c.input.as_str(), c.cursor), ("var nüé", 6));
        c.delete_forward();
        assert_eq!(c.input, "var nü");
    }

    #[test]
    fn command_line_readline_deletes() {
        let mut c = line("env  staging prod", 12);
        c.delete_word();
        assert_eq!((c.input.as_str(), c.cursor), ("env   prod", 5));
        c.delete_word();
        assert_eq!((c.input.as_str(), c.cursor), (" prod", 0));
        let mut c = line("w out.http", 2);
        c.kill_to_end();
        assert_eq!(c.input, "w ");
        let mut c = line("w out.http", 2);
        c.delete_back_to(0);
        assert_eq!((c.input.as_str(), c.cursor), ("out.http", 0));
    }
}
