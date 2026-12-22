//! `CSI 22 J` and `CSI n + T` must change the backend screen at their exact
//! position in the byte stream, on every backend.

#[cfg(test)]
mod tests {
    use crate::backend::VtBackend;
    use crate::event::TermEvent;
    use crate::term::{BackendExt, Term};

    fn screen<B: BackendExt + Send + Sync + 'static>(term: &Term<B>) -> Vec<String> {
        let backend = term.backend.read();
        (0..backend.get_rows())
            .map(|r| {
                let line: String = backend
                    .get_screen_line(r)
                    .iter()
                    .map(|c| if c.char() == '\0' { ' ' } else { c.char() })
                    .collect();
                line.trim_end().to_string()
            })
            .collect()
    }

    fn pushed_lines<B: BackendExt + Send + Sync + 'static>(term: &Term<B>) -> Vec<String> {
        let mut out = Vec::new();
        for ev in term.drain_render_events() {
            let lines = match ev {
                TermEvent::ScrollbackPush(l) => vec![l],
                TermEvent::ScrollbackPushBatch(v) => v,
                _ => continue,
            };
            for l in lines {
                let s: String = l.cells.iter().map(|c| c.char()).collect();
                out.push(s.replace('\0', " ").trim_end().to_string());
            }
        }
        out
    }

    fn run_move_screen<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        // The text after the sequence arrives in the same chunk.
        term.write_input(b"one\r\ntwo\r\n$ \x1b[22J\x1b[Hnew").unwrap();
        assert_eq!(screen(&term), ["new", "", "", ""]);
        assert_eq!(pushed_lines(&term), ["one", "two", "$"]);
    }

    fn run_move_screen_keeps_cursor<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"one\r\nab\x1b[22Jc").unwrap();
        assert_eq!(screen(&term), ["", "  c", "", ""]);
    }

    fn run_move_screen_with_margins<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[2;2H\x1b[22J").unwrap();
        assert_eq!(screen(&term), ["", "", "", ""]);
        assert_eq!(pushed_lines(&term), ["a", "b", "c", "d"]);
        // The region is still active: a line feed on its last row scrolls it only.
        term.write_input(b"\x1b[1;1Htop\x1b[2;1Htwo\x1b[3;1Hthree\n").unwrap();
        assert_eq!(screen(&term), ["top", "three", "", ""]);
    }

    fn run_move_screen_alt<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"\x1b[?1049h\x1b[Hvim\x1b[22J").unwrap();
        assert_eq!(screen(&term), ["", "", "", ""]);
        assert!(pushed_lines(&term).is_empty());
    }

    fn run_unscroll<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"a\r\nb\x1b[2+T").unwrap();
        assert_eq!(screen(&term), ["", "", "a", "b"]);
    }

    /// Margins set before a resize must not stop CSI 22 J afterwards.
    fn run_move_screen_after_resize<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"\x1b[2;3r\x1b[2;1Hab").unwrap();
        term.resize(6, 20).unwrap();
        let cursor = term.backend.read().get_cursor();
        assert_eq!(cursor.col, 2);
        term.write_input(b"\x1b[22J").unwrap();
        assert!(screen(&term).iter().all(|row| row.is_empty()), "{:?}", screen(&term));
    }

    macro_rules! suite {
        ($name:ident, $ty:ty) => {
            mod $name {
                use super::*;
                fn new() -> $ty {
                    <$ty>::new(4, 20).unwrap()
                }
                #[test]
                fn move_screen() {
                    run_move_screen(new());
                }
                #[test]
                fn move_screen_keeps_cursor() {
                    run_move_screen_keeps_cursor(new());
                }
                #[test]
                fn move_screen_with_margins() {
                    run_move_screen_with_margins(new());
                }
                #[test]
                fn move_screen_after_resize() {
                    run_move_screen_after_resize(new());
                }
                #[test]
                fn move_screen_alt() {
                    run_move_screen_alt(new());
                }
                #[test]
                fn unscroll() {
                    run_unscroll(new());
                }
            }
        };
    }

    #[cfg(feature = "backend-libvtermrs")]
    suite!(libvtermrs, crate::backend::libvtermrs::LibvtermrsBackend);
    #[cfg(feature = "backend-wezterm")]
    suite!(wezterm, crate::backend::wezterm::WeztermBackend);
    #[cfg(feature = "backend-ghostty")]
    suite!(ghostty, crate::backend::ghostty::GhosttyBackend);
    #[cfg(feature = "backend-alacritty")]
    suite!(alacritty, crate::backend::alacritty::AlacrittyBackend);
}
