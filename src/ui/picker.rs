//! Floating list picker (environment switcher, history in M5).

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Clear, List, ListItem, ListState};

pub enum PickerAction {
    SelectEnv,
    History,
}

pub struct Picker {
    pub title: String,
    pub items: Vec<String>,
    pub selected: usize,
    pub action: PickerAction,
}

impl Picker {
    pub fn new(title: impl Into<String>, items: Vec<String>, action: PickerAction) -> Self {
        Self {
            title: title.into(),
            items,
            selected: 0,
            action,
        }
    }

    pub fn select_next(&mut self) {
        if !self.items.is_empty() {
            self.selected = (self.selected + 1) % self.items.len();
        }
    }

    pub fn select_prev(&mut self) {
        if !self.items.is_empty() {
            self.selected = (self.selected + self.items.len() - 1) % self.items.len();
        }
    }

    pub fn current(&self) -> Option<&str> {
        self.items.get(self.selected).map(String::as_str)
    }
}

pub fn draw_picker(f: &mut Frame, picker: &Picker) {
    let height = (picker.items.len() as u16 + 2).clamp(3, 14);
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
    let block = Block::bordered()
        .title(Line::from(format!(" {} ", picker.title)))
        .border_style(Style::default().fg(Color::Blue));
    let items: Vec<ListItem> = picker
        .items
        .iter()
        .map(|i| ListItem::new(i.as_str()))
        .collect();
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
