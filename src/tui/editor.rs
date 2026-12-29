//! Minimal multi-line text input.

use ratatui::crossterm::event::KeyCode;

#[derive(Debug, Clone)]
pub struct Editor {
    /// Never empty.
    lines: Vec<String>,
    row: usize,
    /// In characters, at most the length of the current line.
    column: usize,
}

impl Editor {
    /// Starts with the cursor at the end of the text.
    pub fn new(text: &str) -> Self {
        let mut editor = Self {
            lines: vec![String::new()],
            row: 0,
            column: 0,
        };
        editor.insert(text);
        editor
    }

    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    /// Row and column of the cursor.
    pub fn cursor(&self) -> (usize, usize) {
        (self.row, self.column)
    }

    /// Inserts typed or pasted text. Terminals paste line breaks as `\r`.
    pub fn insert(&mut self, text: &str) {
        for c in text.replace("\r\n", "\n").chars() {
            match c {
                '\n' | '\r' => {
                    let at = self.byte(self.column);
                    let rest = self.lines[self.row].split_off(at);
                    self.row += 1;
                    self.column = 0;
                    self.lines.insert(self.row, rest);
                }
                '\t' => self.insert_char(' '),
                c if c.is_control() => {}
                c => self.insert_char(c),
            }
        }
    }

    pub fn on_key(&mut self, key: KeyCode) {
        match key {
            KeyCode::Char(c) => self.insert_char(c),
            KeyCode::Enter => self.insert("\n"),
            KeyCode::Backspace => {
                let moved = self.step_back();
                if moved {
                    self.delete();
                }
            }
            KeyCode::Delete => self.delete(),
            KeyCode::Left => {
                self.step_back();
            }
            KeyCode::Right => {
                if self.column < self.len() {
                    self.column += 1;
                } else if self.row + 1 < self.lines.len() {
                    self.row += 1;
                    self.column = 0;
                }
            }
            KeyCode::Up => self.move_to(self.row.saturating_sub(1)),
            KeyCode::Down => self.move_to(self.row + 1),
            KeyCode::Home => self.column = 0,
            KeyCode::End => self.column = self.len(),
            _ => {}
        }
    }

    fn insert_char(&mut self, c: char) {
        let at = self.byte(self.column);
        self.lines[self.row].insert(at, c);
        self.column += 1;
    }

    /// Removes the character, or line break, at the cursor.
    fn delete(&mut self) {
        if self.column < self.len() {
            let at = self.byte(self.column);
            self.lines[self.row].remove(at);
        } else if self.row + 1 < self.lines.len() {
            let next = self.lines.remove(self.row + 1);
            self.lines[self.row].push_str(&next);
        }
    }

    /// Returns whether there was anything before the cursor.
    fn step_back(&mut self) -> bool {
        if self.column > 0 {
            self.column -= 1;
        } else if self.row > 0 {
            self.row -= 1;
            self.column = self.len();
        } else {
            return false;
        }
        true
    }

    fn move_to(&mut self, row: usize) {
        self.row = row.min(self.lines.len() - 1);
        self.column = self.column.min(self.len());
    }

    fn len(&self) -> usize {
        self.lines[self.row].chars().count()
    }

    fn byte(&self, column: usize) -> usize {
        let line = &self.lines[self.row];
        line.char_indices()
            .nth(column)
            .map_or(line.len(), |(i, _)| i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_across_lines_and_wide_characters() {
        let mut editor = Editor::new("аня Аня\r\nbob\rcat\n");
        assert_eq!(editor.lines(), ["аня Аня", "bob", "cat", ""]);
        editor.on_key(KeyCode::Backspace); // joins the empty line
        editor.on_key(KeyCode::Backspace);
        assert_eq!(editor.lines(), ["аня Аня", "bob", "ca"]);
        editor.on_key(KeyCode::Up);
        editor.on_key(KeyCode::Up);
        assert_eq!(editor.cursor(), (0, 2));
        editor.on_key(KeyCode::Delete);
        editor.on_key(KeyCode::Char('ю'));
        assert_eq!(editor.lines()[0], "аню Аня");
        editor.on_key(KeyCode::End);
        editor.on_key(KeyCode::Right); // to the start of the next line
        editor.on_key(KeyCode::Enter);
        assert_eq!(editor.lines(), ["аню Аня", "", "bob", "ca"]);
        for _ in 0..50 {
            editor.on_key(KeyCode::Backspace);
        }
        assert_eq!(
            (editor.lines()[0].as_str(), editor.cursor()),
            ("bob", (0, 0))
        );
    }
}
