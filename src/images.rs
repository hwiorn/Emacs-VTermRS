//! Where images were shown, in stream order.
//!
//! Emacs draws images as overlays, which redraws delete. It places them again
//! by the lines logged here, counted like those of `links`.

use crate::osc_interceptor::{RowShift, ScrollRegion};

const MAX_OPS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageOp {
    /// An image event belongs to this position. Lines of the alternate screen
    /// count from its top.
    Place { line: i64, col: u16, alt: bool },
    /// The images from LINE on are gone.
    EraseFrom { line: i64, alt: bool },
    /// The lines FIRST..LAST moved BY lines; those moved out of there are gone.
    Move { first: i64, last: i64, by: i64, alt: bool },
    /// A new width wrapped the main screen's text differently: from each line
    /// on, in ascending order, lines moved by the second number.
    Reflow(Vec<(i64, i64)>),
}

#[derive(Default)]
pub struct ImageLog {
    ops: Vec<ImageOp>,
    /// Rows about to move: how, the margins, and the cursor row and the number
    /// of scrolled lines before.
    pub shifting: Option<(RowShift, ScrollRegion, i64, i64)>,
}

/// The rows of the main screen's text up to the cursor.
pub struct Layout {
    /// Whether each line goes on in the next one. The last is the cursor's.
    pub wrapped: Vec<bool>,
    pub cursor_line: i64,
    pub cols: i64,
}

impl Layout {
    /// The first line and the number of rows of each line of text, newest first.
    fn text_lines(&self) -> Vec<(i64, i64)> {
        let first = self.cursor_line + 1 - self.wrapped.len() as i64;
        let mut lines = Vec::new();
        let mut end = self.wrapped.len();
        for i in (0..self.wrapped.len()).rev() {
            if i == 0 || !self.wrapped[i - 1] {
                lines.push((first + i as i64, (end - i) as i64));
                end = i;
            }
        }
        lines
    }

    /// How the lines moved on the way to the layout NEW, as in `ImageOp::Reflow`.
    pub fn moves_to(&self, new: &Layout) -> Vec<(i64, i64)> {
        let mut moves: Vec<(i64, i64)> = Vec::new();
        let old_lines = self.text_lines();
        let pairs = old_lines.iter().zip(new.text_lines()).collect::<Vec<_>>();
        for (&(old_first, old_rows), (new_first, new_rows)) in pairs.into_iter().rev() {
            for row in 0..old_rows {
                let new_row = (row * self.cols / new.cols.max(1)).min(new_rows - 1);
                let by = new_first + new_row - (old_first + row);
                if moves.last().map_or(by != 0, |&(_, last)| last != by) {
                    moves.push((old_first + row, by));
                }
            }
        }
        let below = new.cursor_line - self.cursor_line;
        if moves.last().map_or(below != 0, |&(_, last)| last != below) {
            moves.push((self.cursor_line + 1, below));
        }
        moves
    }
}

impl ImageLog {
    pub fn push(&mut self, op: ImageOp) {
        if let (
            Some(ImageOp::EraseFrom { line: last, alt: last_alt }),
            ImageOp::EraseFrom { line, alt },
        ) = (self.ops.last(), &op)
        {
            // Programs that redraw in a loop erase the same lines again.
            if last_alt == alt && last <= line {
                return;
            }
        }
        if self.ops.len() >= MAX_OPS {
            self.ops.remove(0);
        }
        self.ops.push(op);
    }

    pub fn take(&mut self) -> Vec<ImageOp> {
        std::mem::take(&mut self.ops)
    }
}
