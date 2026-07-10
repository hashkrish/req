//! Sidebar: .http files in the project, with the open file's requests
//! nested beneath it for quick jumps.

use std::path::{Path, PathBuf};

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, List, ListItem, ListState};

const SKIP_DIRS: &[&str] = &["node_modules", "target", ".git", "vendor", "dist"];
const MAX_DEPTH: usize = 3;

pub enum TreeEntry {
    File(PathBuf),
    /// A request in the currently open file: display label + 0-based line.
    Request {
        label: String,
        line: usize,
    },
}

pub struct Sidebar {
    pub entries: Vec<TreeEntry>,
    pub selected: usize,
}

impl Sidebar {
    /// Build the tree: all .http files under `project_dir`, with the
    /// requests of `current` (already parsed by the caller) inlined under it.
    pub fn build(project_dir: &Path, current: &Path, requests: &[(String, usize)]) -> Self {
        let mut files = Vec::new();
        collect_http_files(project_dir, 0, &mut files);
        files.sort();

        let current = current
            .canonicalize()
            .unwrap_or_else(|_| current.to_path_buf());
        let mut entries = Vec::new();
        let mut selected = 0;
        for file in files {
            let is_current = file.canonicalize().map(|f| f == current).unwrap_or(false);
            if is_current {
                selected = entries.len();
            }
            entries.push(TreeEntry::File(file.clone()));
            if is_current {
                for (label, line) in requests {
                    entries.push(TreeEntry::Request {
                        label: label.clone(),
                        line: *line,
                    });
                }
            }
        }
        // The open buffer may be a not-yet-written file outside the scan.
        if entries.is_empty() {
            entries.push(TreeEntry::File(current));
        }
        Self { entries, selected }
    }

    pub fn select_next(&mut self) {
        if !self.entries.is_empty() {
            self.selected = (self.selected + 1) % self.entries.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.entries.is_empty() {
            self.selected = (self.selected + self.entries.len() - 1) % self.entries.len();
        }
    }

    pub fn current(&self) -> Option<&TreeEntry> {
        self.entries.get(self.selected)
    }
}

fn collect_http_files(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.filter_map(Result::ok) {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if !name.starts_with('.') && !SKIP_DIRS.contains(&name.as_ref()) {
                collect_http_files(&path, depth + 1, out);
            }
        } else if path.extension().is_some_and(|e| e == "http" || e == "rest") {
            out.push(path);
        }
    }
}

pub fn draw_sidebar(
    f: &mut Frame,
    sidebar: &Sidebar,
    project_dir: &Path,
    area: Rect,
    focused: bool,
) {
    let border_style = if focused {
        Style::default().fg(Color::Blue)
    } else {
        Style::default().fg(Color::DarkGray)
    };
    let block = Block::new()
        .borders(Borders::RIGHT)
        .border_style(border_style);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let items: Vec<ListItem> = sidebar
        .entries
        .iter()
        .map(|e| match e {
            TreeEntry::File(p) => {
                let name = p
                    .strip_prefix(project_dir)
                    .unwrap_or(p)
                    .display()
                    .to_string();
                ListItem::new(Line::styled(
                    name,
                    Style::default().add_modifier(Modifier::BOLD),
                ))
            }
            TreeEntry::Request { label, .. } => ListItem::new(Line::styled(
                format!("  {label}"),
                Style::default().fg(Color::Cyan),
            )),
        })
        .collect();
    let list = List::new(items).highlight_style(
        Style::default()
            .bg(Color::Blue)
            .fg(Color::Black)
            .add_modifier(Modifier::BOLD),
    );
    let mut state = ListState::default().with_selected(Some(sidebar.selected));
    f.render_stateful_widget(list, inner, &mut state);
}
