//! Where the commands of a terminal start, from the marks of its shell (OSC 133).

use crate::images::TextMove;

/// More prompts than any scrollback has.
const MAX_PROMPTS: usize = 20_000;

/// The place after each prompt as (line, column), in ascending order. Lines are
/// numbered from the start of the terminal, like those of links.
#[derive(Default)]
pub struct Prompts {
    places: Vec<(i64, u16)>,
    /// The last prompt was erased: its end, if that is printed again, is a new one.
    last_erased: bool,
}

impl Prompts {
    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// A prompt starts here. What was below is gone, or this is the same prompt
    /// drawn again.
    pub fn start(&mut self, line: i64, col: u16) {
        self.places.truncate(self.places.partition_point(|&(other, _)| other < line));
        if self.places.len() >= MAX_PROMPTS {
            self.places.drain(..MAX_PROMPTS / 10);
        }
        self.places.push((line, col));
        self.last_erased = false;
    }

    /// The last prompt ends here.
    pub fn end(&mut self, line: i64, col: u16) {
        if self.last_erased {
            // Shells print the prompt again after C-l, but not what comes before it.
            self.start(line, col);
        } else if let Some(last) = self.places.last_mut().filter(|(start, _)| *start <= line) {
            *last = (line, col);
        }
    }

    pub fn forget_before(&mut self, line: i64) {
        self.places.drain(..self.places.partition_point(|&(other, _)| other < line));
    }

    /// The rows from LINE on were erased.
    pub fn erase_from(&mut self, line: i64) {
        self.erase_after(line, None);
    }

    /// Everything after COL in LINE was erased, or all of LINE without COL.
    pub fn erase_after(&mut self, line: i64, col: Option<u16>) {
        let keep = self.places.partition_point(|&place| match col {
            Some(col) => place <= (line, col),
            None => place.0 < line,
        });
        self.last_erased |= keep < self.places.len();
        self.places.truncate(keep);
    }

    /// The lines FIRST..LAST moved BY lines; those moved out of there are gone.
    pub fn move_rows(&mut self, first: i64, last: i64, by: i64) {
        let before = |line: i64| self.places.partition_point(|&(other, _)| other < line);
        let (start, end) = (before(first), before(last));
        let (start, end) = if by > 0 {
            let kept = before(last - by).max(start);
            self.places.drain(kept..end);
            (start, kept)
        } else {
            let kept = before(first - by).min(end);
            self.places.drain(start..kept);
            (start, end - (kept - start))
        };
        for (line, _) in &mut self.places[start..end] {
            *line += by;
        }
    }

    /// Follow text that was wrapped again for NEW_COLS columns instead of OLD_COLS.
    pub fn reflow(&mut self, moves: &[TextMove], old_cols: i64, new_cols: i64) {
        let new_cols = new_cols.max(1);
        for (line, col) in &mut self.places {
            let after = moves.partition_point(|text| text.old_first <= *line);
            let Some(text) = after.checked_sub(1).map(|i| moves[i]) else {
                continue;
            };
            let row = *line - text.old_first;
            if row >= text.old_rows {
                // Below the last line of text.
                *line = text.new_first + text.new_rows + (row - text.old_rows);
                continue;
            }
            let offset = row * old_cols + i64::from(*col).min(old_cols);
            let new_row = (offset / new_cols).min(text.new_rows - 1);
            *line = text.new_first + new_row;
            *col = (offset - new_row * new_cols).min(new_cols) as u16;
        }
    }

    pub fn between(&self, lines: std::ops::Range<i64>) -> &[(i64, u16)] {
        let start = self.places.partition_point(|&(line, _)| line < lines.start);
        let end = self.places.partition_point(|&(line, _)| line < lines.end);
        &self.places[start..end.max(start)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_follow_the_text() {
        let mut prompts = Prompts::default();
        for line in [0, 3, 7] {
            prompts.start(line, 0);
            prompts.end(line, 12);
        }
        assert_eq!(prompts.between(1..8), [(3, 12), (7, 12)]);
        // The screen was cleared, and a prompt of two rows is drawn.
        prompts.start(5, 0);
        prompts.end(6, 2);
        assert_eq!(prompts.between(0..99), [(0, 12), (3, 12), (6, 2)]);
        // Half the width: the lines at 0 and 2 take two rows, and so do two prompts.
        let text = |old_first, old_rows, new_first, new_rows| TextMove { old_first, old_rows, new_first, new_rows };
        let moves =
            [text(0, 1, 0, 2), text(1, 1, 2, 1), text(2, 1, 3, 2), text(3, 1, 5, 2), text(4, 1, 7, 1), text(5, 2, 8, 3)];
        prompts.reflow(&moves, 20, 10);
        assert_eq!(prompts.between(0..99), [(1, 2), (6, 2), (10, 2)]);
        // And back: a prompt in the last row of a wrapped line.
        let back = moves.map(|m| text(m.new_first, m.new_rows, m.old_first, m.old_rows));
        prompts.reflow(&back, 10, 20);
        assert_eq!(prompts.between(0..99), [(0, 12), (3, 12), (6, 2)]);
        prompts.forget_before(3);
        assert_eq!(prompts.between(0..99), [(3, 12), (6, 2)]);
        // Two rows inserted at line 5, then the first three lines deleted.
        prompts.move_rows(5, 9, 2);
        prompts.move_rows(0, 8, -3);
        assert_eq!(prompts.between(0..99), [(0, 12), (8, 2)]);
        // The end of a prompt that was erased is one, but does not move another.
        prompts.erase_after(8, Some(2));
        prompts.erase_after(8, Some(1));
        prompts.end(4, 9);
        assert_eq!(prompts.between(0..99), [(0, 12), (4, 9)]);
        prompts.erase_from(0);
        assert!(prompts.is_empty());
        assert!(prompts.between(9..3).is_empty());
    }
}
