//! Where images were shown, in stream order.
//!
//! Emacs draws images as overlays, which redraws delete. It places them again
//! by the lines logged here, counted like those of `links`.

use crate::backend::{Cell, VtBackend};
use crate::osc_interceptor::KittyKey;
use crate::event::ImagePlace;
use crate::osc_interceptor::{RowShift, ScrollRegion};

const MAX_OPS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageOp {
    /// An image event belongs to this position. Lines of the alternate screen
    /// count from its top.
    Place { line: i64, col: u16, alt: bool },
    /// The Kitty images are gone that cover LINE and COL and have the z-index Z, where
    /// None stands for any.
    Delete { line: Option<i64>, col: Option<u16>, z: Option<i32>, alt: bool },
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

/// The first line and the number of rows of a line of text, before and after it was
/// wrapped again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextMove {
    pub old_first: i64,
    pub old_rows: i64,
    pub new_first: i64,
    pub new_rows: i64,
}

/// How one row of text wraps and how many logical columns it holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WrappedRow {
    /// Whether this row goes on in the next one.
    pub wrapped: bool,
    /// Whether the first cell of this row is a wide character (width > 1).
    pub starts_wide: bool,
    /// Number of logical columns in this row (including extra width when a wide
    /// character occupies the last column), or 0 to fall back to `Layout.cols`.
    pub cols: u16,
    /// Whether the last cell is an unwritten cell left free before a wide
    /// character that wrapped to the next row.
    pub trailing_spacer: bool,
}

impl WrappedRow {
    pub fn plain(wrapped: bool, cols: u16) -> Self {
        Self {
            wrapped,
            starts_wide: false,
            cols,
            trailing_spacer: false,
        }
    }

    pub fn from_cells(cells: &[Cell], wrapped: bool) -> Self {
        let starts_wide = cells.first().is_some_and(|c| c.width > 1);
        let last = cells.last();
        let cols = match last {
            Some(c) if c.width > 1 => (cells.len().saturating_sub(1) + usize::from(c.width)) as u16,
            _ => cells.len() as u16,
        };
        let trailing_spacer = last.is_some_and(|c| c.width == 1 && c.char_count == 0);
        Self {
            wrapped,
            starts_wide,
            cols,
            trailing_spacer,
        }
    }

    pub fn from_screen(backend: &dyn VtBackend, row: u16, cols: u16) -> Self {
        let wrapped = backend.is_row_wrapped(row);
        let starts_wide = cols > 0 && backend.get_screen_cell(row, 0).width > 1;
        let (row_cols, trailing_spacer) = if wrapped && cols > 0 {
            let last = backend.get_screen_cell(row, cols - 1);
            let row_cols = if last.width > 1 {
                cols - 1 + u16::from(last.width)
            } else {
                cols
            };
            (row_cols, last.width == 1 && last.char_count == 0)
        } else {
            (cols, false)
        };
        Self {
            wrapped,
            starts_wide,
            cols: row_cols,
            trailing_spacer,
        }
    }

    /// Logical columns of this wrapped row before NEXT.
    pub fn logical_width(&self, next: Option<&WrappedRow>, fallback_cols: i64) -> i64 {
        let base = if self.cols > 0 { i64::from(self.cols) } else { fallback_cols };
        if self.trailing_spacer && next.is_some_and(|n| n.starts_wide) {
            (base - 1).max(1)
        } else {
            base.max(1)
        }
    }
}

/// The rows of the main screen and its history.
pub struct Layout {
    /// Wrap and column metadata for each row.
    pub rows: Vec<WrappedRow>,
    /// The line of the last row.
    pub last_line: i64,
    pub cols: i64,
}

impl Layout {
    fn first_line(&self) -> i64 {
        self.last_line + 1 - self.rows.len() as i64
    }

    /// Logical column width of LINE when it wraps into the following row.
    pub fn row_width(&self, line: i64) -> i64 {
        let fallback = self.cols.max(1);
        let Ok(idx) = usize::try_from(line - self.first_line()) else {
            return fallback;
        };
        let Some(row) = self.rows.get(idx) else {
            return fallback;
        };
        row.logical_width(self.rows.get(idx + 1), fallback)
    }

    /// Logical column offset of (LINE, COL) from the start of the logical line
    /// beginning at TEXT_FIRST.
    pub fn logical_offset(&self, text_first: i64, line: i64, col: i64) -> i64 {
        let mut offset = 0i64;
        for l in text_first..line {
            offset += self.row_width(l);
        }
        offset + col
    }

    /// Map a logical column OFFSET within the logical line TEXT_FIRST..TEXT_FIRST+TEXT_ROWS
    /// back to (line, col).
    pub fn pos_at_offset(&self, text_first: i64, text_rows: i64, offset: i64) -> (i64, i64) {
        let mut rem = offset.max(0);
        for r in 0..text_rows.saturating_sub(1) {
            let w = self.row_width(text_first + r);
            if rem < w {
                return (text_first + r, rem);
            }
            rem -= w;
        }
        (text_first + text_rows.saturating_sub(1), rem)
    }

    /// The first line and the number of rows of each line of text, beginning with
    /// the row at START.
    fn text_lines(&self, start: i64) -> impl Iterator<Item = (i64, i64)> + '_ {
        let mut line = start.max(self.first_line());
        let skipped = ((line - self.first_line()) as usize).min(self.rows.len());
        self.rows[skipped..]
            .split_inclusive(|row| !row.wrapped)
            .map(move |rows| {
                let first = line;
                line += rows.len() as i64;
                (first, rows.len() as i64)
            })
    }

    /// Where each line of text went on the way to the layout NEW. The rows before
    /// START did not change.
    ///
    /// The text at START is the same in both. The cursor is no guide: it can end up
    /// in another line, and blank rows below the text come and go.
    pub fn text_moves(&self, new: &Layout, start: i64) -> Vec<TextMove> {
        self.text_lines(start)
            .zip(new.text_lines(start))
            .map(|((old_first, old_rows), (new_first, new_rows))| TextMove {
                old_first,
                old_rows,
                new_first,
                new_rows,
            })
            .collect()
    }

    /// The same as `ImageOp::Reflow` has it.
    pub fn row_moves(&self, new: &Layout, text_moves: &[TextMove]) -> Vec<(i64, i64)> {
        let mut moves: Vec<(i64, i64)> = Vec::new();
        for &TextMove { old_first, old_rows, new_first, new_rows } in text_moves {
            for row in 0..old_rows {
                let offset = self.logical_offset(old_first, old_first + row, 0);
                let (new_line, _) = new.pos_at_offset(new_first, new_rows, offset);
                let by = new_line - (old_first + row);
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

/// How far above the screen images are remembered. A wider screen can show them
/// again.
const REMEMBERED_LINES: i64 = 1000;
const MAX_SHOWN: usize = 256;

/// The cells that a Kitty image covers, and which of several images is above.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KittyArea {
    pub columns: u32,
    pub rows: u32,
    pub z: i32,
}

/// Where the images are now, for clients that only get the current screen.
#[derive(Default)]
pub struct ShownImages {
    last_number: u64,
    images: Vec<(ImagePlace, Option<KittyKey>)>,
    /// The ids of shown images for which the program gave none.
    given_ids: Vec<u32>,
    /// The areas of the Kitty images among them, by number.
    areas: Vec<(u64, KittyArea)>,
}

impl ShownImages {
    /// Add an image at LINE and COL, which replaces the same Kitty image there, or
    /// anywhere if its placement has a number. Images that came without an id get
    /// another each time, and GIVEN, so that any of them counts as the same.
    pub fn place(
        &mut self,
        line: i64,
        col: u16,
        alt: bool,
        kitty: Option<KittyKey>,
        given: bool,
        area: Option<KittyArea>,
    ) -> ImagePlace {
        let images = &self.images;
        self.given_ids
            .retain(|&id| images.iter().any(|(_, key)| key.is_some_and(|key| key.0 == id)));
        if let Some((id, _)) = kitty.filter(|&(id, _)| given && !self.given_ids.contains(&id)) {
            self.given_ids.push(id);
        }
        let numbered = kitty.is_some_and(|(_, placement)| placement > 0);
        let given_ids = &self.given_ids;
        let given = |key: Option<KittyKey>| {
            key.is_some_and(|(id, placement)| placement == 0 && given_ids.contains(&id))
        };
        self.images.retain(|&((_, l, c, a), key)| {
            let same = key == kitty || (given(key) && given(kitty));
            !same || !(numbered || (l, c, a) == (line, col, alt))
        });
        if self.images.len() >= MAX_SHOWN {
            // Give up the main screen's topmost one, or else the oldest.
            let first = self.images.iter().enumerate().min_by_key(|(_, &((number, line, _, alt), _))| {
                (alt, if alt { 0 } else { line }, number)
            });
            if let Some((index, _)) = first {
                self.images.remove(index);
            }
        }
        self.last_number += 1;
        let place = (self.last_number, line, col, alt);
        self.images.push((place, kitty));
        let images = &self.images;
        self.areas.retain(|(number, _)| images.iter().any(|(place, _)| place.0 == *number));
        self.areas.extend(area.map(|area| (self.last_number, area)));
        place
    }

    /// Whether the image with NUMBER is still somewhere.
    pub fn has(&self, number: u64) -> bool {
        self.images.iter().any(|(place, _)| place.0 == number)
    }

    /// Remove the placement KITTY, which is every one of the image if it has no
    /// number, or all images without one.
    pub fn delete(&mut self, kitty: Option<KittyKey>) {
        self.images.retain(|&(_, key)| match (kitty, key) {
            (None, _) => false,
            (Some((id, 0)), Some((other, _))) => id != other,
            _ => key != kitty,
        });
    }

    pub fn apply(&mut self, op: &ImageOp) {
        match op {
            ImageOp::Place { .. } => {}
            ImageOp::Delete { line, col, z, alt } => {
                let areas = &self.areas;
                self.images.retain(|&((number, first, left, a), _)| {
                    let Some((_, area)) = areas.iter().find(|(other, _)| *other == number) else {
                        return true;
                    };
                    let rows = first..first + i64::from(area.rows);
                    let columns = u32::from(left)..u32::from(left) + area.columns;
                    let hit = a == *alt
                        && line.map_or(true, |line| rows.contains(&line))
                        && col.map_or(true, |col| columns.contains(&u32::from(col)))
                        && z.map_or(true, |z| z == area.z);
                    !hit
                });
            }
            ImageOp::EraseFrom { line: first, alt } => self
                .images
                .retain(|((_, line, _, a), _)| a != alt || line < first),
            ImageOp::Move { first, last, by, alt } => {
                let lines = *first..*last;
                self.images.retain_mut(|((_, line, _, a), _)| {
                    if a != alt || !lines.contains(line) {
                        return true;
                    }
                    *line += by;
                    lines.contains(line)
                });
            }
            ImageOp::Reflow(moves) => {
                for ((_, line, _, alt), _) in &mut self.images {
                    let shift = moves.iter().rev().find(|(first, _)| first <= line);
                    if let (false, Some((_, by))) = (*alt, shift) {
                        *line += by;
                    }
                }
            }
        }
    }

    /// The images that the screen, whose first line is SCROLLED, shows or can show
    /// again.
    pub fn places(&mut self, scrolled: i64) -> Vec<ImagePlace> {
        self.images
            .retain(|&((_, line, _, alt), _)| alt || line >= scrolled - REMEMBERED_LINES);
        self.images.iter().map(|&(place, _)| place).collect()
    }
}
