//! Where the commands of a terminal start, from the marks of its shell (OSC 133).

/// More prompts than any scrollback has.
const MAX_PROMPTS: usize = 20_000;

/// The place after each prompt as (line, column), in ascending order. Lines are
/// numbered from the start of the terminal, like those of links.
#[derive(Default)]
pub struct Prompts(Vec<(i64, u16)>);

impl Prompts {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// A prompt starts here. What was below is gone, or this is the same prompt
    /// drawn again.
    pub fn start(&mut self, line: i64, col: u16) {
        self.0.truncate(self.0.partition_point(|&(other, _)| other < line));
        if self.0.len() >= MAX_PROMPTS {
            self.0.drain(..MAX_PROMPTS / 10);
        }
        self.0.push((line, col));
    }

    /// The last prompt ends here.
    pub fn end(&mut self, line: i64, col: u16) {
        if let Some(last) = self.0.last_mut().filter(|(start, _)| *start <= line) {
            *last = (line, col);
        }
    }

    pub fn forget_before(&mut self, line: i64) {
        self.0.drain(..self.0.partition_point(|&(other, _)| other < line));
    }

    /// Follow text that was wrapped again for NEW_COLS columns instead of
    /// OLD_COLS. MOVES is as in `ImageOp::Reflow`. This is exact for a prompt whose
    /// row begins a line, as nearly all do.
    pub fn reflow(&mut self, moves: &[(i64, i64)], old_cols: i64, new_cols: i64) {
        let new_cols = new_cols.max(1);
        for (line, col) in &mut self.0 {
            let after = moves.partition_point(|&(from, _)| from <= *line);
            let by = after.checked_sub(1).map_or(0, |i| moves[i].1);
            *line += by;
            let col_in_line = i64::from(*col).min(old_cols);
            if col_in_line >= new_cols {
                *line += col_in_line / new_cols;
                *col = (col_in_line % new_cols) as u16;
            }
        }
    }

    pub fn between(&self, lines: std::ops::Range<i64>) -> &[(i64, u16)] {
        let start = self.0.partition_point(|&(line, _)| line < lines.start);
        let end = self.0.partition_point(|&(line, _)| line < lines.end);
        &self.0[start..end.max(start)]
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
        // Half the width: a line before the second prompt takes one more row.
        prompts.reflow(&[(1, 1)], 20, 10);
        assert_eq!(prompts.between(0..99), [(1, 2), (5, 2), (7, 2)]);
        prompts.forget_before(5);
        assert_eq!(prompts.between(0..99), [(5, 2), (7, 2)]);
        assert!(prompts.between(9..3).is_empty());
    }
}
