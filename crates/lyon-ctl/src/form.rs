//! A form for the interactive interface: text, choice and toggle fields.
//!
//! Keys: Up and Down (or Tab and Shift-Tab) move between fields; Left and
//! Right, or Space, change a choice or toggle; typing edits text, with Left,
//! Right, Home, End, Backspace, Delete and Ctrl-U (clear); Enter moves on,
//! and on the last field submits; Ctrl-S submits from anywhere; Esc cancels.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

pub enum Value {
    Text { text: String, cursor: usize, placeholder: String, secret: bool },
    Choice { options: Vec<String>, index: usize },
    Toggle(bool),
}

pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub help: String,
    pub value: Value,
}

impl Field {
    pub fn text(key: &'static str, label: &'static str, value: &str, help: &str) -> Field {
        Field {
            key,
            label,
            help: help.into(),
            value: Value::Text {
                text: value.into(),
                cursor: value.chars().count(),
                placeholder: String::new(),
                secret: false,
            },
        }
    }

    /// Shown dimmed while the field is empty: what an empty field stands for.
    pub fn placeholder(mut self, p: &str) -> Field {
        if let Value::Text { placeholder, .. } = &mut self.value {
            *placeholder = p.into();
        }
        self
    }

    /// Shown as dots.
    pub fn secret(mut self) -> Field {
        if let Value::Text { secret, .. } = &mut self.value {
            *secret = true;
        }
        self
    }

    pub fn choice(key: &'static str, label: &'static str, options: &[&str], index: usize, help: &str) -> Field {
        Field {
            key,
            label,
            help: help.into(),
            value: Value::Choice { options: options.iter().map(|o| o.to_string()).collect(), index },
        }
    }

    pub fn toggle(key: &'static str, label: &'static str, on: bool, help: &str) -> Field {
        Field { key, label, help: help.into(), value: Value::Toggle(on) }
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Stay,
    Submit,
    Cancel,
}

pub struct Form {
    pub title: String,
    /// What Ctrl-S does, as the bottom line names it: "create", "save".
    pub submit: &'static str,
    pub fields: Vec<Field>,
    pub focus: usize,
    /// Why the last submit was refused.
    pub error: Option<String>,
}

impl Form {
    pub fn new(title: impl Into<String>, submit: &'static str, fields: Vec<Field>) -> Form {
        Form { title: title.into(), submit, fields, focus: 0, error: None }
    }

    fn field(&self, key: &str) -> &Field {
        self.fields.iter().find(|f| f.key == key).unwrap_or_else(|| panic!("no field {key}"))
    }

    pub fn text(&self, key: &str) -> String {
        match &self.field(key).value {
            Value::Text { text, .. } => text.clone(),
            _ => panic!("{key} is no text field"),
        }
    }

    pub fn on(&self, key: &str) -> bool {
        match &self.field(key).value {
            Value::Toggle(on) => *on,
            _ => panic!("{key} is no toggle"),
        }
    }

    pub fn index(&self, key: &str) -> usize {
        match &self.field(key).value {
            Value::Choice { index, .. } => *index,
            _ => panic!("{key} is no choice"),
        }
    }

    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let last = self.fields.len().saturating_sub(1);
        match k.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Char('s') if ctrl => return Outcome::Submit,
            KeyCode::Enter if self.focus == last => return Outcome::Submit,
            KeyCode::Enter | KeyCode::Down | KeyCode::Tab => self.focus = (self.focus + 1).min(last),
            KeyCode::Up | KeyCode::BackTab => self.focus = self.focus.saturating_sub(1),
            _ => self.edit(k),
        }
        Outcome::Stay
    }

    fn edit(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match &mut self.fields[self.focus].value {
            Value::Text { text, cursor, .. } => {
                let at = |t: &str, c: usize| t.char_indices().nth(c).map_or(t.len(), |(i, _)| i);
                let n = text.chars().count();
                match k.code {
                    KeyCode::Char('u') if ctrl => {
                        text.clear();
                        *cursor = 0;
                    }
                    KeyCode::Char('a') if ctrl => *cursor = 0,
                    KeyCode::Char('e') if ctrl => *cursor = n,
                    KeyCode::Char(c) if !ctrl => {
                        text.insert(at(text, *cursor), c);
                        *cursor += 1;
                    }
                    KeyCode::Backspace if *cursor > 0 => {
                        *cursor -= 1;
                        text.remove(at(text, *cursor));
                    }
                    KeyCode::Delete if *cursor < n => {
                        text.remove(at(text, *cursor));
                    }
                    KeyCode::Left => *cursor = cursor.saturating_sub(1),
                    KeyCode::Right => *cursor = (*cursor + 1).min(n),
                    KeyCode::Home => *cursor = 0,
                    KeyCode::End => *cursor = n,
                    _ => {}
                }
            }
            Value::Choice { options, index } => match k.code {
                KeyCode::Left => *index = (*index + options.len() - 1) % options.len(),
                KeyCode::Right | KeyCode::Char(' ') => *index = (*index + 1) % options.len(),
                _ => {}
            },
            Value::Toggle(on) => {
                if matches!(k.code, KeyCode::Left | KeyCode::Right | KeyCode::Char(' ')) {
                    *on = !*on;
                }
            }
        }
    }

    pub fn render(&self, f: &mut Frame, area: Rect) {
        let width = area.width.saturating_sub(4).clamp(area.width.min(40), 100);
        let inner_w = width.saturating_sub(4) as usize;
        let help = &self.fields[self.focus].help;
        let help_lines = wrap_count(help, inner_w) as u16;
        let error_lines = self.error.as_ref().map_or(0, |e| wrap_count(e, inner_w) as u16 + 1);
        let rows = self.fields.len() as u16;
        let height = (rows + help_lines + error_lines + 3).min(area.height.saturating_sub(2)).max(8);
        let popup = area.centered(Constraint::Length(width), Constraint::Length(height));
        f.render_widget(Clear, popup);
        let block = Block::bordered()
            .title(Line::from(format!(" {} ", self.title)).bold())
            .title_bottom(Line::from(format!(" Enter next · Ctrl-S {} · Esc cancel ", self.submit)).dim())
            .border_style(Style::new().fg(Color::Cyan));
        let inner = block.inner(popup);
        f.render_widget(block, popup);
        let [list, notes] =
            Layout::vertical([Constraint::Min(1), Constraint::Length(help_lines + error_lines + 1)]).areas(inner);

        let label_w = 22u16.min(list.width / 2);
        let n = list.height as usize;
        let start = if self.focus >= n { self.focus + 1 - n } else { 0 };
        for (row, fld) in self.fields.iter().enumerate().skip(start).take(n) {
            let y = list.y + (row - start) as u16;
            let focused = row == self.focus;
            let label_style = if focused {
                Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD)
            } else {
                Style::new()
            };
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(if focused { "› " } else { "  " }, label_style),
                    Span::styled(fld.label, label_style),
                ])),
                Rect { x: list.x, y, width: label_w, height: 1 },
            );
            let value_area = Rect { x: list.x + label_w, y, width: list.width.saturating_sub(label_w), height: 1 };
            let line = match &fld.value {
                Value::Text { text, cursor, placeholder, secret } => {
                    let shown: String = if *secret { "•".repeat(text.chars().count()) } else { text.clone() };
                    // Scrolled so the cursor stays in view.
                    let room = value_area.width.saturating_sub(1) as usize;
                    let skip = cursor.saturating_sub(room);
                    if focused {
                        f.set_cursor_position(Position::new(
                            value_area.x + (cursor - skip) as u16,
                            value_area.y,
                        ));
                    }
                    if text.is_empty() {
                        Line::from(Span::styled(placeholder.clone(), Style::new().dim()))
                    } else {
                        Line::from(shown.chars().skip(skip).collect::<String>())
                    }
                }
                Value::Choice { options, index } => Line::from(vec![
                    Span::styled("‹ ", Style::new().dim()),
                    Span::styled(options[*index].clone(), Style::new().bold()),
                    Span::styled(" ›", Style::new().dim()),
                ]),
                Value::Toggle(on) => Line::from(if *on {
                    Span::styled("[x] yes", Style::new().fg(Color::Green))
                } else {
                    Span::styled("[ ] no", Style::new().dim())
                }),
            };
            f.render_widget(Paragraph::new(line), value_area);
        }

        let mut lines = vec![Line::from("")];
        if let Some(e) = &self.error {
            lines.push(Line::from(Span::styled(e.clone(), Style::new().fg(Color::Red).bold())));
            lines.push(Line::from(""));
        }
        lines.push(Line::from(Span::styled(help.clone(), Style::new().dim())));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), notes);
    }
}

/// How many rows `text` takes wrapped at `width` (about: by words).
pub fn wrap_count(text: &str, width: usize) -> usize {
    if width == 0 {
        return 1;
    }
    text.lines()
        .map(|line| {
            let mut rows = 1;
            let mut col = 0;
            for word in line.split(' ') {
                let w = word.chars().count();
                if col > 0 && col + 1 + w > width {
                    rows += 1 + w / width;
                    col = w % width;
                } else {
                    col += if col > 0 { 1 } else { 0 } + w;
                }
            }
            rows
        })
        .sum::<usize>()
        .max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(form: &mut Form, code: KeyCode) -> Outcome {
        form.key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn typing_moving_and_submitting() {
        let mut form = Form::new(
            "t",
            "save",
            vec![
                Field::text("a", "A", "16G", ""),
                Field::choice("b", "B", &["x", "y", "z"], 0, ""),
                Field::toggle("c", "C", false, ""),
            ],
        );
        press(&mut form, KeyCode::Backspace);
        press(&mut form, KeyCode::Backspace);
        press(&mut form, KeyCode::Char('2'));
        press(&mut form, KeyCode::Char('4'));
        press(&mut form, KeyCode::Left);
        press(&mut form, KeyCode::Left);
        press(&mut form, KeyCode::Char('é'));
        assert_eq!(form.text("a"), "1é24");
        assert_eq!(press(&mut form, KeyCode::Enter), Outcome::Stay);
        press(&mut form, KeyCode::Left);
        assert_eq!(form.index("b"), 2);
        press(&mut form, KeyCode::Down);
        press(&mut form, KeyCode::Char(' '));
        assert!(form.on("c"));
        assert_eq!(press(&mut form, KeyCode::Enter), Outcome::Submit);
        assert_eq!(press(&mut form, KeyCode::Esc), Outcome::Cancel);
    }

    #[test]
    fn wrapping() {
        assert_eq!(wrap_count("", 10), 1);
        assert_eq!(wrap_count("aaaa bbbb cccc", 10), 2);
        assert_eq!(wrap_count("one\ntwo", 10), 2);
    }
}
