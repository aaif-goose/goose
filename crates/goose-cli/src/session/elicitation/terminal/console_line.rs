use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use unicode_segmentation::UnicodeSegmentation;

#[derive(Default)]
pub(super) struct ConsoleLine {
    text: String,
    cursor: usize,
}

impl ConsoleLine {
    fn previous_position(&self) -> usize {
        let (before, _) = self.text.split_at(self.cursor);
        before
            .char_indices()
            .next_back()
            .map_or(0, |(index, _)| index)
    }

    fn next_position(&self) -> usize {
        let (_, after) = self.text.split_at(self.cursor);
        self.cursor + after.chars().next().map_or(0, char::len_utf8)
    }

    pub(super) fn edit(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Left => self.cursor = self.previous_position(),
            KeyCode::Right => self.cursor = self.next_position(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.text.len(),
            KeyCode::Backspace => {
                let previous = self.previous_position();
                self.text.replace_range(previous..self.cursor, "");
                self.cursor = previous;
            }
            KeyCode::Delete => self
                .text
                .replace_range(self.cursor..self.next_position(), ""),
            KeyCode::Char(ch)
                if !ch.is_control()
                    && (!key.modifiers.contains(KeyModifiers::CONTROL)
                        || key.modifiers.contains(KeyModifiers::ALT)) =>
            {
                self.text.insert(self.cursor, ch);
                self.cursor += ch.len_utf8();
            }
            _ => return false,
        }
        true
    }

    pub(super) fn into_text(self) -> String {
        self.text
    }

    pub(super) fn visible_text(&self, width: usize) -> (&str, usize) {
        let (before, suffix) = self.text.split_at(self.cursor);
        let current_width = suffix
            .graphemes(true)
            .next()
            .map_or(0, console::measure_text_width);
        let available_before_cursor = width.saturating_sub(current_width);
        let mut column = 0;
        let mut start = before.len();
        for (index, grapheme) in before.grapheme_indices(true).rev() {
            let grapheme_width = console::measure_text_width(grapheme);
            if column + grapheme_width > available_before_cursor {
                break;
            }
            column += grapheme_width;
            start = index;
        }
        let mut end = self.cursor;
        let mut visible_width = column;
        for grapheme in suffix.graphemes(true) {
            visible_width += console::measure_text_width(grapheme);
            if visible_width > width {
                break;
            }
            end += grapheme.len();
        }
        let visible = self
            .text
            .get(start..end)
            .expect("visible text starts and ends at UTF-8 boundaries");
        (visible, column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(line: &mut ConsoleLine, keys: impl IntoIterator<Item = KeyCode>) {
        for code in keys {
            assert!(line.edit(KeyEvent::new(code, KeyModifiers::NONE)));
        }
    }

    #[test]
    fn backspace_removes_the_character_before_the_cursor() {
        use KeyCode::*;

        let mut line = ConsoleLine::default();
        edit(&mut line, [Char('a'), Char('b'), Left, Backspace]);
        assert_eq!(line.visible_text(80), ("b", 0));
        assert_eq!(line.into_text(), "b");
    }

    #[test]
    fn navigation_insertion_and_delete_edit_the_same_answer() {
        use KeyCode::*;

        let mut line = ConsoleLine::default();
        edit(
            &mut line,
            [
                Char('a'),
                Char('b'),
                Home,
                Right,
                Delete,
                Char('é'),
                Home,
                Char('界'),
                End,
                Char('!'),
            ],
        );
        assert_eq!(line.into_text(), "界aé!");
    }

    #[test]
    fn visible_segment_fits_without_losing_the_answer() {
        use KeyCode::*;

        let mut line = ConsoleLine::default();
        edit(&mut line, "abcdef".chars().map(Char));
        assert_eq!(line.visible_text(3), ("def", 3));
        edit(&mut line, [Left, Left]);
        assert_eq!(line.visible_text(3), ("cde", 2));
        edit(&mut line, [Home, Char('界'), Home]);
        assert_eq!(line.visible_text(3), ("界a", 0));
        assert_eq!(line.into_text(), "界abcdef");
    }
}
