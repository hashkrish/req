pub mod highlight;
pub mod picker;
pub mod tree;

use edtui::{EditorMode, EditorState, EditorTheme, EditorView};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Paragraph, Widget};

use crate::app::{App, Focus};

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

pub fn draw(f: &mut Frame, app: &mut App) {
    let [mut main, status_row, cmd_row] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());

    if app.sidebar.is_some() {
        let [tree_area, rest] =
            Layout::horizontal([Constraint::Length(32), Constraint::Min(1)]).areas(main);
        if let Some(sidebar) = &app.sidebar {
            tree::draw_sidebar(
                f,
                sidebar,
                app.project_dir(),
                tree_area,
                app.focus == Focus::Tree,
            );
        }
        main = rest;
    }

    if app.response.is_some() {
        // Side-by-side on wide terminals, stacked otherwise.
        let (editor_area, response_area) = if main.width >= 110 {
            let [l, r] =
                Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)])
                    .areas(main);
            (l, r)
        } else {
            let [t, b] = Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)])
                .areas(main);
            (t, b)
        };
        draw_editor(f, app, editor_area);
        draw_response(f, app, response_area, main.width >= 110);
    } else {
        draw_editor(f, app, main);
    }

    draw_statusline(f, app, status_row);
    draw_command_row(f, app, cmd_row);

    if let Some(p) = &app.picker {
        picker::draw_picker(f, p);
    }
}

fn editor_theme(focused: bool) -> EditorTheme<'static> {
    let cursor = if focused {
        Style::default().add_modifier(Modifier::REVERSED)
    } else {
        Style::default()
    };
    EditorTheme::default()
        .base(Style::default())
        .cursor_style(cursor)
        .selection_style(Style::default().bg(Color::DarkGray))
        .hide_status_line()
}

fn draw_editor(f: &mut Frame, app: &mut App, area: Rect) {
    EditorView::new(&mut app.buffer.state)
        .theme(editor_theme(app.focus == Focus::Editor))
        .render(area, f.buffer_mut());
}

fn draw_response(f: &mut Frame, app: &mut App, area: Rect, side_by_side: bool) {
    let focused = app.focus == Focus::Response;
    let Some(resp) = app.response.as_mut() else {
        return;
    };

    let status_color = match resp.data.status {
        200..=299 => Color::Green,
        300..=399 => Color::Cyan,
        400..=499 => Color::Yellow,
        _ => Color::Red,
    };
    let border_style = if focused {
        Style::default().fg(status_color)
    } else {
        Style::default().fg(Color::DarkGray)
    };

    let mut flags = String::new();
    if resp.show_headers {
        flags.push_str(" +headers");
    }
    if resp.raw {
        flags.push_str(" raw");
    }
    let title = Line::from(vec![
        Span::styled(
            format!(" {} ", resp.data.status_summary()),
            Style::default()
                .fg(status_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("· {} ", resp.label),
            Style::default().fg(Color::DarkGray),
        ),
        Span::styled(flags, Style::default().fg(Color::DarkGray)),
    ]);

    let block = Block::new()
        .borders(if side_by_side {
            Borders::LEFT
        } else {
            Borders::TOP
        })
        .border_style(border_style)
        .title(title);
    let inner = block.inner(area);
    block.render(area, f.buffer_mut());

    EditorView::new(&mut resp.state)
        .theme(editor_theme(focused))
        .render(inner, f.buffer_mut());
}

/// The edtui state that currently receives keys, if any (the tree has none).
fn focused_editor(app: &App) -> Option<&EditorState> {
    match app.focus {
        Focus::Editor => Some(&app.buffer.state),
        Focus::Response => app.response.as_ref().map(|r| &r.state),
        Focus::Tree => None,
    }
}

fn draw_statusline(f: &mut Frame, app: &App, area: Rect) {
    let (mode_label, mode_color) = if app.command.is_some() {
        (" COMMAND ", Color::Cyan)
    } else {
        match focused_editor(app).map(|s| s.mode) {
            None => (" TREE ", Color::Cyan),
            Some(EditorMode::Normal) => (" NORMAL ", Color::Blue),
            Some(EditorMode::Insert) => (" INSERT ", Color::Green),
            Some(EditorMode::Visual) => (" VISUAL ", Color::Magenta),
            Some(EditorMode::Search) => (" SEARCH ", Color::Yellow),
        }
    };

    let mut file = app.buffer.file_name();
    if app.buffer.is_modified() {
        file.push_str(" [+]");
    }
    let env = app
        .env_name
        .as_deref()
        .map(|e| format!(" env:{e} "))
        .unwrap_or_default();

    let mut left_spans = vec![
        Span::styled(
            mode_label,
            Style::default()
                .fg(Color::Black)
                .bg(mode_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(file, Style::default().add_modifier(Modifier::BOLD)),
        Span::styled(env, Style::default().fg(Color::Cyan)),
    ];
    if let Some(in_flight) = &app.in_flight {
        let frame = (in_flight.started.elapsed().as_millis() / 80) as usize % SPINNER.len();
        left_spans.push(Span::styled(
            format!(
                " {} {} {} ",
                SPINNER[frame],
                in_flight.label,
                crate::client::format_duration(in_flight.started.elapsed())
            ),
            Style::default().fg(Color::Yellow),
        ));
    }
    let left = Line::from(left_spans);

    let cursor = app.buffer.cursor();
    let mut right_text = String::new();
    if let Some(p) = app.pending {
        right_text.push(p);
        right_text.push(' ');
    }
    right_text.push_str(&format!("{}:{} ", cursor.row + 1, cursor.col + 1));
    let right = Line::from(right_text).right_aligned();

    let bg = Style::default().bg(Color::Black);
    f.render_widget(Paragraph::new(left).style(bg), area);
    f.render_widget(Paragraph::new(right).style(bg), area);
}

fn draw_command_row(f: &mut Frame, app: &App, area: Rect) {
    if let Some(cmd) = &app.command {
        let line = Line::from(format!(":{}", cmd.input));
        f.render_widget(Paragraph::new(line), area);
        f.set_cursor_position(Position::new(area.x + 1 + cmd.cursor as u16, area.y));
    } else if let Some(state) = focused_editor(app).filter(|s| s.mode == EditorMode::Search) {
        // edtui's own status line (which echoes the pattern) is hidden, so
        // the pattern being typed is echoed here vim-style.
        let pattern = state.search_pattern();
        let width = pattern.chars().count() as u16;
        f.render_widget(Paragraph::new(format!("/{pattern}")), area);
        f.set_cursor_position(Position::new(area.x + 1 + width, area.y));
    } else if let Some(msg) = &app.status {
        let style = if msg.is_error {
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        f.render_widget(Paragraph::new(msg.text.as_str()).style(style), area);
    } else if app.in_flight.is_some() {
        f.render_widget(
            Paragraph::new("sending… (esc to cancel)").style(Style::default().fg(Color::DarkGray)),
            area,
        );
    }
}
