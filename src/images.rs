//! Where images were shown, in stream order.
//!
//! Emacs draws images as overlays, which redraws delete. It places them again
//! by the lines logged here, counted like those of `links`.

const MAX_OPS: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageOp {
    /// An image event belongs to this position. Lines of the alternate screen
    /// count from its top.
    Place { line: i64, col: u16, alt: bool },
    /// The images from LINE on are gone.
    EraseFrom { line: i64, alt: bool },
    /// A resize moved the main screen's lines by this much.
    Shift(i64),
}

#[derive(Default)]
pub struct ImageLog {
    ops: Vec<ImageOp>,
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
