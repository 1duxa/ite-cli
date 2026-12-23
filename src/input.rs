//! A small text box and keyboard layout helpers.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_width::UnicodeWidthChar;

#[derive(Default, Clone)]
pub struct TextInput {
    chars: Vec<char>,
    pub cursor: usize,
    /// The next typed character replaces everything, like selected text.
    pub replace: bool,
}

impl TextInput {
    pub fn new(s: &str) -> Self {
        let chars: Vec<char> = s.chars().collect();
        TextInput { cursor: chars.len(), chars, replace: false }
    }

    pub fn text(&self) -> String {
        self.chars.iter().collect()
    }

    pub fn len(&self) -> usize {
        self.chars.len()
    }

    pub fn insert(&mut self, s: &str) {
        if std::mem::take(&mut self.replace) {
            self.chars.clear();
            self.cursor = 0;
        }
        for c in s.chars().filter(|c| !c.is_control() || *c == '\n') {
            self.chars.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    fn word_left(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 && self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !self.chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    fn word_right(&self) -> usize {
        let mut i = self.cursor;
        while i < self.len() && !self.chars[i].is_whitespace() {
            i += 1;
        }
        while i < self.len() && self.chars[i].is_whitespace() {
            i += 1;
        }
        i
    }

    /// Returns false when the key means nothing to a text box.
    pub fn key(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        match k.code {
            // Ctrl+Alt with a letter outside ASCII is AltGr (ґ on Windows).
            KeyCode::Char(c) if ctrl == alt && (!ctrl || !c.is_ascii()) => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                return true;
            }
            KeyCode::Char(c) if ctrl => match latin(c) {
                'w' => {
                    let to = self.word_left();
                    self.chars.drain(to..self.cursor);
                    self.cursor = to;
                }
                'u' => {
                    self.chars.drain(..self.cursor);
                    self.cursor = 0;
                }
                'a' => self.cursor = 0,
                'e' => self.cursor = self.len(),
                _ => return false,
            },
            KeyCode::Backspace if self.replace => self.insert(""),
            KeyCode::Backspace if ctrl || alt => {
                let to = self.word_left();
                self.chars.drain(to..self.cursor);
                self.cursor = to;
            }
            KeyCode::Backspace if self.cursor > 0 => {
                self.cursor -= 1;
                self.chars.remove(self.cursor);
            }
            KeyCode::Delete if self.cursor < self.len() => {
                self.chars.remove(self.cursor);
            }
            KeyCode::Left if ctrl => self.cursor = self.word_left(),
            KeyCode::Right if ctrl => self.cursor = self.word_right(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => self.cursor = (self.cursor + 1).min(self.len()),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.len(),
            KeyCode::Backspace | KeyCode::Delete => {}
            _ => return false,
        }
        self.replace = false;
        true
    }

    /// Lines wrapped to `width` columns, and the cursor as (row, column).
    pub fn wrap(&self, width: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(2);
        let (mut lines, mut col, mut at) = (vec![String::new()], 0, (0, 0));
        for (i, &c) in self.chars.iter().enumerate() {
            let w = c.width().unwrap_or(0);
            if c != '\n' && col + w > width {
                lines.push(String::new());
                col = 0;
            }
            if i == self.cursor {
                at = (lines.len() - 1, col);
            }
            if c == '\n' {
                lines.push(String::new());
                col = 0;
            } else {
                lines.last_mut().unwrap().push(c);
                col += w;
            }
        }
        if self.cursor == self.len() {
            if col >= width {
                lines.push(String::new());
                col = 0;
            }
            at = (lines.len() - 1, col);
        }
        (lines, at)
    }
}

/// The Latin letter on the same key, so that commands work while a Ukrainian
/// or Russian layout is active.
pub fn latin(c: char) -> char {
    const CYR: &str = "йцукенгшщзхїъфіывапролджєэячсмитьбю";
    const LAT: &str = "qwertyuiop[]]assdfghjkl;''zxcvbnm,.";
    let lower = c.to_lowercase().next().unwrap_or(c);
    match CYR.chars().position(|x| x == lower) {
        Some(i) => {
            let l = LAT.as_bytes()[i] as char;
            if c.is_uppercase() { l.to_ascii_uppercase() } else { l }
        }
        None => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout() {
        let typed: String = "оліфегтвзішщЩЫ".chars().map(latin).collect();
        assert_eq!(typed, "jksatundpsioOS");
        assert_eq!(latin('j'), 'j');
    }

    #[test]
    fn editing_and_wrapping() {
        let mut t = TextInput::new("09:00");
        t.replace = true;
        t.insert("9");
        assert_eq!(t.text(), "9");
        let t = TextInput::new("абвг\nд");
        assert_eq!(t.wrap(3), (vec!["абв".into(), "г".into(), "д".into()], (2, 1)));
        assert_eq!(TextInput::new("abc").wrap(3).1, (1, 0));
    }
}
