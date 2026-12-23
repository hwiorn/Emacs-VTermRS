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
    /// The margins at this point of the stream.
    pub region: ScrollRegion,
    /// The main screen when the alternate one was shown.
    pub hidden: Option<Layout>,
    /// An image was shown on the alternate screen since that was last blank.
    alt_images: bool,
}

/// The rows of the main screen and its history.
pub struct Layout {
    /// Whether each row goes on in the next one.
    pub wrapped: Vec<bool>,
    /// The line of the last row.
    pub last_line: i64,
    pub cols: i64,
}

impl Layout {
    /// The first line and the number of rows of each line of text.
    fn text_lines(&self) -> impl Iterator<Item = (i64, i64)> + '_ {
        let mut line = self.last_line + 1 - self.wrapped.len() as i64;
        self.wrapped
            .split_inclusive(|wrapped| !wrapped)
            .map(move |rows| {
                let first = line;
                line += rows.len() as i64;
                (first, rows.len() as i64)
            })
    }

    /// How the lines moved on the way to the layout NEW, as in `ImageOp::Reflow`.
    ///
    /// Both start with the same line of text. The cursor is no guide: it can
    /// end up in another line, and blank rows below the text come and go.
    pub fn moves_to(&self, new: &Layout) -> Vec<(i64, i64)> {
        let mut moves: Vec<(i64, i64)> = Vec::new();
        for ((old_first, old_rows), (new_first, new_rows)) in
            self.text_lines().zip(new.text_lines())
        {
            for row in 0..old_rows {
                let new_row = (row * self.cols / new.cols.max(1)).min(new_rows - 1);
                let by = new_first + new_row - (old_first + row);
                if moves.last().map_or(by != 0, |&(_, last)| last != by) {
                    moves.push((old_first + row, by));
                }
            }
        }
        moves
    }
}

impl ImageLog {
    /// Whether text that scrolls the alternate screen moves images there.
    pub fn alt_images(&self) -> bool {
        self.alt_images
    }

    pub fn push(&mut self, op: ImageOp) {
        match op {
            ImageOp::Place { alt: true, .. } => self.alt_images = true,
            ImageOp::EraseFrom { line: 0, alt: true } => self.alt_images = false,
            _ => {}
        }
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
        if let (
            Some(ImageOp::Move { first, last, by, alt }),
            ImageOp::Move { first: next_first, last: next_last, by: next_by, alt: next_alt },
        ) = (self.ops.last_mut(), &op)
        {
            // Scrolling moves the same rows again, for each line of output.
            let same_rows = *first == *next_first && *last == *next_last;
            // Below a region that saves its rows, they are one line later each time.
            let moved_rows =
                *by > 0 && *next_first == *first + *by && *next_last == *last + next_by;
            if *alt == *next_alt && by.signum() == next_by.signum() && (same_rows || moved_rows) {
                *last = *next_last;
                *by += *next_by;
                return;
            }
        }
        if self.ops.len() >= MAX_OPS {
            // Each image event needs its place.
            let is_place = |op: &ImageOp| matches!(op, ImageOp::Place { .. });
            let oldest = self.ops.iter().position(|op| !is_place(op));
            self.ops.remove(oldest.unwrap_or(0));
        }
        self.ops.push(op);
    }

    pub fn take(&mut self) -> Vec<ImageOp> {
        std::mem::take(&mut self.ops)
    }
}
