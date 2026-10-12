//! Floating list picker (environments, history, requests) with fzf-style
//! type-to-filter: printable keys narrow the list, arrows/ctrl move, Enter
//! picks. Filtering is fzf-like: space-separated terms each match as a
//! case-insensitive subsequence, in any order.

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, List, ListItem, ListState};

pub enum PickerAction {
    SelectEnv,
    History,
    GotoRequest,
}

pub struct Picker {
    pub title: String,
    items: Vec<String>,
    pub filter: String,
    /// Indices into `items` that match `filter`: items whose terms appear in
    /// typed order first, each group in item order.
    visible: Vec<usize>,
    /// Index into `visible`.
    pub selected: usize,
    pub action: PickerAction,
}

impl Picker {
    pub fn new(title: impl Into<String>, items: Vec<String>, action: PickerAction) -> Self {
        let visible = (0..items.len()).collect();
        Self {
            title: title.into(),
            items,
            filter: String::new(),
            visible,
            selected: 0,
            action,
        }
    }

    /// Pre-highlight `item` (e.g. the active environment).
    pub fn select_item(&mut self, item: &str) {
        if let Some(idx) = self.visible.iter().position(|&i| self.items[i] == item) {
            self.selected = idx;
        }
    }

    pub fn push_filter(&mut self, c: char) {
        self.filter.push(c);
        self.refilter();
    }

    pub fn pop_filter(&mut self) {
        self.filter.pop();
        self.refilter();
    }

    /// Readline `ctrl-w`: drop trailing spaces, then the word before them.
    pub fn pop_word(&mut self) {
        let kept = self
            .filter
            .trim_end()
            .trim_end_matches(|c: char| !c.is_whitespace());
        self.filter.truncate(kept.len());
        self.refilter();
    }

    pub fn clear_filter(&mut self) {
        self.filter.clear();
        self.refilter();
    }

    fn refilter(&mut self) {
        let terms: Vec<&str> = self.filter.split_whitespace().collect();
        let in_order = terms.concat();
        let mut visible: Vec<usize> = (0..self.items.len())
            .filter(|&i| terms.iter().all(|t| fuzzy_match(&self.items[i], t)))
            .collect();
        // Stable sort: in-order matches first, original order within each.
        visible.sort_by_key(|&i| !fuzzy_match(&self.items[i], &in_order));
        self.visible = visible;
        self.selected = 0;
    }

    pub fn select_next(&mut self) {
        if !self.visible.is_empty() {
            self.selected = (self.selected + 1) % self.visible.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.visible.is_empty() {
            self.selected = (self.selected + self.visible.len() - 1) % self.visible.len();
        }
    }

    pub fn current(&self) -> Option<&str> {
        self.current_index().map(|i| self.items[i].as_str())
    }

    /// Index into the original (unfiltered) item list, for callers that keep
    /// a parallel vec (history entries, request lines).
    pub fn current_index(&self) -> Option<usize> {
        self.visible.get(self.selected).copied()
    }

    fn visible_items(&self) -> impl Iterator<Item = &str> {
        self.visible.iter().map(|&i| self.items[i].as_str())
    }
}

/// True when every char of `needle` appears in `hay` in order
/// (case-insensitive) — the fzf subsequence rule.
fn fuzzy_match(hay: &str, needle: &str) -> bool {
    let mut hay = hay.chars().flat_map(char::to_lowercase);
    needle
        .chars()
        .flat_map(char::to_lowercase)
        .all(|n| hay.any(|h| h == n))
}

pub fn draw_picker(f: &mut Frame, picker: &Picker) {
    let height = (picker.visible.len() as u16 + 2).clamp(3, 14);
    let width = picker
        .items
        .iter()
        .map(|i| i.chars().count())
        .max()
        .unwrap_or(0)
        .max(picker.title.chars().count() + 2)
        .clamp(24, 70) as u16
        + 4;

    let [area] = Layout::horizontal([Constraint::Length(width)])
        .flex(Flex::Center)
        .areas(f.area());
    let [area] = Layout::vertical([Constraint::Length(height)])
        .flex(Flex::Center)
        .areas(area);
    render_list(f, picker, area);
}

fn render_list(f: &mut Frame, picker: &Picker, area: Rect) {
    f.render_widget(Clear, area);
    let mut block = Block::bordered()
        .title(Line::from(format!(" {} ", picker.title)))
        .border_style(Style::default().fg(Color::Blue));
    if !picker.filter.is_empty() {
        block = block.title_bottom(Line::from(format!(
            " {} {}/{} ",
            picker.filter,
            picker.visible.len(),
            picker.items.len()
        )));
    }
    let items: Vec<ListItem> = picker.visible_items().map(ListItem::new).collect();
    let list = List::new(items)
        .block(block)
        .highlight_style(
            Style::default()
                .bg(Color::Blue)
                .fg(Color::Black)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸ ");
    let mut state = ListState::default().with_selected(Some(picker.selected));
    f.render_stateful_widget(list, area, &mut state);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker(items: &[&str]) -> Picker {
        Picker::new(
            "t",
            items.iter().map(|s| s.to_string()).collect(),
            PickerAction::GotoRequest,
        )
    }

    #[test]
    fn fuzzy_is_case_insensitive_subsequence() {
        assert!(fuzzy_match("Get User Profile", "gup"));
        assert!(fuzzy_match("login", ""));
        assert!(!fuzzy_match("login", "logout"));
        assert!(!fuzzy_match("abc", "ca"));
    }

    #[test]
    fn filter_narrows_and_maps_to_original_index() {
        let mut p = picker(&["login", "list users", "logout"]);
        p.push_filter('o');
        p.push_filter('u');
        // "logout" (index 2) is the only o..u subsequence match.
        assert_eq!(p.current(), Some("logout"));
        assert_eq!(p.current_index(), Some(2));
    }

    #[test]
    fn backspace_widens_and_resets_selection() {
        let mut p = picker(&["alpha", "beta"]);
        p.push_filter('x');
        assert_eq!(p.current(), None);
        p.pop_filter();
        assert_eq!(p.current(), Some("alpha"));
        p.select_next();
        assert_eq!(p.current(), Some("beta"));
    }

    #[test]
    fn terms_match_in_any_order() {
        let mut p = picker(&["list users", "get user", "user list"]);
        for c in "user list".chars() {
            p.push_filter(c);
        }
        // Both orders match; the typed order ranks first.
        assert_eq!(p.current(), Some("user list"));
        p.select_next();
        assert_eq!(p.current(), Some("list users"));
        p.select_next();
        assert_eq!(p.current(), Some("user list"));
    }

    #[test]
    fn every_term_must_match() {
        let mut p = picker(&["login", "logout"]);
        for c in "lo out".chars() {
            p.push_filter(c);
        }
        assert_eq!(p.current(), Some("logout"));
        p.select_next();
        assert_eq!(p.current(), Some("logout"));
    }

    #[test]
    fn readline_deletes() {
        let mut p = picker(&["get user", "list users"]);
        for c in "list us  ".chars() {
            p.push_filter(c);
        }
        p.pop_word();
        assert_eq!(p.filter, "list ");
        p.pop_word();
        assert_eq!(p.filter, "");
        p.pop_word();
        assert_eq!(p.filter, "");
        for c in "zz".chars() {
            p.push_filter(c);
        }
        assert_eq!(p.current(), None);
        p.clear_filter();
        assert_eq!(p.current(), Some("get user"));
    }

    #[test]
    fn select_item_preselects() {
        let mut p = picker(&["local", "staging", "prod"]);
        p.select_item("staging");
        assert_eq!(p.current(), Some("staging"));
    }
}
