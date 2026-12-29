//! `CSI 22 J` and `CSI n + T` must change the backend screen at their exact
//! position in the byte stream, on every backend.

#[cfg(test)]
mod tests {
    use crate::backend::VtBackend;
    use crate::event::TermEvent;
    use crate::scrollback::ScrollbackLine;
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

    /// The scrollback as the renderer keeps it, updated by the events of TERM.
    fn follow_scrollback<B: BackendExt + Send + Sync + 'static>(
        term: &Term<B>,
        ring: &mut Vec<String>,
    ) {
        let push = |l: ScrollbackLine, ring: &mut Vec<String>| {
            let s: String = l.cells.iter().map(|c| c.char()).collect();
            ring.push(s.replace('\0', " ").trim_end().to_string());
        };
        for ev in term.drain_render_events() {
            match ev {
                TermEvent::ScrollbackPush(l) => push(l, ring),
                TermEvent::ScrollbackPushBatch(v) => v.into_iter().for_each(|l| push(l, ring)),
                TermEvent::ScrollbackPop(count) => ring.truncate(ring.len().saturating_sub(count)),
                TermEvent::ScrollbackClear => ring.clear(),
                _ => {}
            }
        }
    }

    fn run_invalid_margins<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        for seq in [
            "\x1b[10r\x1b[S",
            "\x1b[10r\x1b[4;1H\n\n",
            "\x1b[3;2r\n\x1b[T",
            "\x1b[4;9r\n\x1b[S",
            "\x1b[?69h\x1b[30;40s\x1b[S\n\n\n\n\n\x1b[?69l",
            "\x1b[?69h\x1b[9;3s\x1b[S\n\n\n\n\n\x1b[?69l",
        ] {
            term.write_input(seq.as_bytes()).unwrap();
            term.write_input(b"\x1b[r\x1b[H\x1b[2Ja\x1b[4;1Hb\n").unwrap();
            assert_eq!(screen(&term), ["", "", "b", ""], "{seq:?}");
        }
    }

    fn run_margins_home_cursor<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"\x1b[3;3H\x1b[2;4rX\x1b[?6h\x1b[2;3rY").unwrap();
        assert_eq!(screen(&term), ["X", "Y", "", ""]);
    }

    fn run_huge_cursor_moves<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        let huge = "\x1b[2147483647";
        term.write_input(format!("abc{huge}D{huge}A{huge}C{huge}B{huge}D!").as_bytes())
            .unwrap();
        term.write_input(b"\x1b[999G\x1bH\x1b[2;30Hq").unwrap();
        assert_eq!(screen(&term), ["abc", &format!("{:>20}", "q"), "", "!"]);
    }

    fn run_shrink_keeps_newest_lines<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"a\r\nb\r\nc\r\n\x1b[41md").unwrap();
        term.resize(2, 20).unwrap();
        assert_eq!(screen(&term), ["c", "d"]);
        assert_eq!(pushed_lines(&term), ["a", "b"]);
        term.write_input(b"\r\ne").unwrap();
        assert_eq!(screen(&term), ["d", "e"]);
    }

    /// A window that gets lower and higher again shows what it did before.
    fn run_growth_brings_lines_back<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 6, 20, 100).unwrap();
        term.resize(6, 20).unwrap();
        let mut ring = Vec::new();
        let long = "0123456789".repeat(3);
        let prompt = "\x1b]133;A\x07$ \x1b]133;B\x07";
        let input = format!(
            "a\r\n{long}\r\n\x1b[41m\u{d55c}\u{ae00}\x1b[m x\r\n{prompt}one\r\nout\r\nb\r\nc\r\n{prompt}"
        );
        term.write_input(input.as_bytes()).unwrap();
        follow_scrollback(&term, &mut ring);
        let shown = screen(&term);
        assert_eq!(shown, ["\u{d55c} \u{ae00}  x", "$ one", "out", "b", "c", "$"]);
        let prompts = prompt_rows(&term);
        assert_eq!(prompts, [(1, 2), (5, 2)]);
        for alt in [false, true] {
            if alt {
                term.write_input(b"\x1b[?1049h\x1b[Hvim").unwrap();
            }
            term.resize(2, 20).unwrap();
            term.resize(6, 20).unwrap();
            if alt {
                term.write_input(b"\x1b[?1049l").unwrap();
            }
            follow_scrollback(&term, &mut ring);
            assert_eq!(screen(&term), shown, "{alt}");
            assert_eq!(ring, ["a", &long[..20], &long[20..]], "{alt}");
            assert_eq!(prompt_rows(&term), prompts, "{alt}");
        }
        let cell = term.backend.read().get_screen_cell(0, 0);
        assert_eq!((cell.width, cell.bg), (2, crate::backend::Color::Indexed(1)));
        // Rows that come back know where their line goes on.
        term.resize(8, 20).unwrap();
        follow_scrollback(&term, &mut ring);
        assert_eq!(screen(&term)[..2], [&long[..20], &long[20..]]);
        term.resize(8, 40).unwrap();
        follow_scrollback(&term, &mut ring);
        assert_eq!(screen(&term)[..2], ["a", &long]);
        assert!(ring.is_empty(), "{ring:?}");
        term.write_input(b"x").unwrap();
        assert_eq!(screen(&term)[7], "$ x");
    }

    /// Lines that an old width cut in parts are whole when they come back.
    fn run_growth_joins_cut_lines<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 24, 80, 100).unwrap();
        let cases = [
            ("0123456789AB".to_string(), 3, [(4, 10), (3, 14), (8, 14)]),
            ("0123456789".repeat(20), 22, [(24, 80), (12, 100), (40, 100)]),
        ];
        for (long, short_lines, sizes) in cases {
            let lines: Vec<String> = std::iter::once(long)
                .chain((0..short_lines).map(|i| format!("s{i}")))
                .collect();
            let (rows, cols) = sizes[0];
            term.resize(rows, cols).unwrap();
            term.write_input(b"\x1b[H\x1b[2J\x1b[3J").unwrap();
            let mut ring = Vec::new();
            follow_scrollback(&term, &mut ring);
            ring.clear();
            term.write_input(lines.join("\r\n").as_bytes()).unwrap();
            for (rows, cols) in &sizes[1..] {
                term.resize(*rows, *cols).unwrap();
            }
            follow_scrollback(&term, &mut ring);
            let cols = usize::from(sizes[2].1);
            let expected: Vec<&str> = lines
                .iter()
                .flat_map(|line| line.as_bytes().chunks(cols))
                .map(|row| std::str::from_utf8(row).unwrap())
                .collect();
            let mut shown = ring;
            shown.extend(screen(&term));
            assert_eq!(shown[..expected.len()], expected);
            assert!(shown[expected.len()..].iter().all(String::is_empty));
        }
    }

    /// Rows of wide characters stay apart, whatever widths wrapped them before.
    fn run_wide_lines_survive_widths<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 9, 3000).unwrap();
        for (widths, is_hidden) in [[9, 10, 7], [10, 11, 7], [11, 10, 7], [12, 8, 7], [80, 50, 40]]
            .into_iter()
            .flat_map(|widths| [(widths, false), (widths, true)])
        {
            for len in (5..27).chain([80, 81, 100, 101]) {
                for blanks in 0..3 {
                    term.resize(4, widths[0]).unwrap();
                    term.write_input(b"\x1b[H\x1b[2J\x1b[3J").unwrap();
                    let mut ring = Vec::new();
                    follow_scrollback(&term, &mut ring);
                    ring.clear();
                    let lines: Vec<String> = (0..6)
                        .map(|i| format!("{i}{}\u{d55c}", "a".repeat(len - 3)))
                        .collect();
                    for line in &lines {
                        let line = format!("{line}{}\r\n", " ".repeat(blanks));
                        term.write_input(line.as_bytes()).unwrap();
                    }
                    if is_hidden {
                        term.write_input(b"\x1b[?1049h\x1b[1;3;4;31;48;5;20m").unwrap();
                    }
                    for (i, width) in widths.iter().enumerate().skip(1) {
                        term.resize(4, *width).unwrap();
                        if is_hidden {
                            // The colors stay for what is written next.
                            term.write_input(b"\x1b[HX").unwrap();
                            let cell = term.backend.read().get_screen_cell(0, 0);
                            assert_eq!((cell.char(), &cell.fg, &cell.bg),
                                ('X', &crate::backend::Color::Indexed(1),
                                 &crate::backend::Color::Indexed(20)));
                            if i + 1 < widths.len() {
                                continue;
                            }
                            term.write_input(b"\x1b[?1049l").unwrap();
                        }
                        follow_scrollback(&term, &mut ring);
                        let mut rows = ring.clone();
                        rows.extend(screen(&term));
                        let text = rows.concat().replace(' ', "");
                        assert_eq!(text, lines.concat(), "{widths:?} {len} {blanks} at {width}");
                        // Each line starts in a row of its own.
                        for i in 0..6 {
                            let start = format!("{i}a");
                            assert!(rows.iter().any(|row| row.starts_with(&start)),
                                "{widths:?} {len} {blanks} at {width}: {rows:?}");
                        }
                    }
                }
            }
        }
    }

    /// Superscript text (SGR 73) is wrapped as any other.
    fn run_superscript_wraps<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 5, 10, 100).unwrap();
        let text = "\u{ac00}\u{b098}\u{b2e4}\u{b77c}\u{b9c8}\u{bc14}\u{c0ac}\u{c544}".repeat(2);
        term.write_input(format!("\x1b[73m{text}\x1b[m\r\nend").as_bytes())
            .unwrap();
        for cols in [14, 20, 10, 40] {
            term.resize(5, cols).unwrap();
        }
        let shown = screen(&term);
        assert_eq!(shown[0].replace(' ', ""), text);
        assert_eq!(shown[1], "end");
    }

    fn run_shrink_drops_blank_rows_first<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"a\r\n$ ").unwrap();
        term.resize(2, 20).unwrap();
        term.write_input(b"x").unwrap();
        assert_eq!(screen(&term), ["a", "$ x"]);
        assert!(pushed_lines(&term).is_empty());
    }

    fn run_width_change_keeps_history<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        let mut ring = Vec::new();
        let lines: Vec<String> = (0..12).map(|i| format!("row{i:02}-abcdefghijklmnopqr")).collect();
        term.write_input(lines.join("\r\n").as_bytes()).unwrap();
        follow_scrollback(&term, &mut ring);
        for cols in [20, 8, 30, 11, 20] {
            term.resize(4, cols).unwrap();
            follow_scrollback(&term, &mut ring);
            let text = ring.concat() + &screen(&term).concat();
            assert_eq!(text, lines.concat(), "{cols} columns");
        }
    }

    fn run_redraw_adds_no_history<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        for _ in 0..5 {
            term.write_input(b"\x1b[H\x1b[2Jone\r\ntwo").unwrap();
        }
        assert_eq!(screen(&term), ["one", "two", "", ""]);
        assert!(pushed_lines(&term).is_empty());

        for screen_mode in ["", "\x1b[?1049h", "\x1b[?2026h"] {
            for row in 1..=4 {
                let fill = "\x1b[Haaaaaaaa\r\nb\r\nc\r\nd";
                let erase = |seq| format!("{screen_mode}{fill}\x1b[{row};3H{seq}x\x1b[?2026l");
                term.write_input(erase("\x1b[2J").as_bytes()).unwrap();
                let mut want = [""; 4];
                want[row - 1] = "  x";
                assert_eq!(screen(&term), want, "{screen_mode:?} row {row}");
            }
        }
        term.write_input(b"\x1b[?1049l\x1b[2J\x1b[Haaaaaaaa\r\nbbbb\r\nc\x1b[2;2H\x1b[1J").unwrap();
        assert_eq!(screen(&term), ["", "  bb", "c", ""]);
    }

    fn run_erase_in_synchronized_update<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        let fill = "\x1b[r\x1b[?6l\x1b[H\x1b[2Jaaaa\r\nbbbb\r\ncccc\r\ndddd";
        for (input, want) in [
            // The saved cursor belongs to the program.
            (
                "\x1b[4;5H\x1b7\x1b[?2026h\x1b[H\x1b[2Jnew\x1b[?2026l\x1b8X",
                ["new", "", "", "    X"],
            ),
            (
                "\x1b[?2026h\x1b[2;3H\x1b[1J\x1b[?2026l",
                ["", "   b", "cccc", "dddd"],
            ),
            (
                "\x1b[2;4r\x1b[?6h\x1b[?2026h\x1b[1;3H\x1b[2J\x1b[?2026l",
                ["", "", "", ""],
            ),
            ("\x1b[2;3H\x1b[01J", ["", "   b", "cccc", "dddd"]),
        ] {
            term.write_input(fill.as_bytes()).unwrap();
            term.write_input(input.as_bytes()).unwrap();
            assert_eq!(screen(&term), want, "{input:?}");
        }
        assert!(pushed_lines(&term).is_empty());
    }

    fn run_soft_reset_ends_insert_mode<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"\x1b[4h\x1b[!p\x1b[Habcd\x1b[1;2HX").unwrap();
        assert_eq!(screen(&term)[0], "aXcd");
    }

    fn run_status_line_keeps_history<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"\x1b[4;1Hstatus\x1b[1;3r\x1b[Ha\r\nb\r\nc\r\nd\r\ne")
            .unwrap();
        assert_eq!(screen(&term), ["c", "d", "e", "status"]);
        assert_eq!(pushed_lines(&term), ["a", "b"]);
    }

    fn run_color_change_after_full_row<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"01234567890123456789\x1b[31mX\x1b[m").unwrap();
        assert_eq!(screen(&term), ["01234567890123456789", "X", "", ""]);
    }

    fn run_alt_screen_modes<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"main").unwrap();
        for mode in [47, 1047, 1049] {
            let enter = format!("\x1b7\x1b[?{mode}h\x1b[H\x1b[2Jalt");
            term.write_input(enter.as_bytes()).unwrap();
            assert_eq!(screen(&term), ["alt", "", "", ""], "{mode}");
            assert!(term.backend.read().is_alt_screen(), "{mode}");
            let leave = format!("\x1b[2J\x1b[?{mode}l\x1b8");
            term.write_input(leave.as_bytes()).unwrap();
            assert_eq!(screen(&term), ["main", "", "", ""], "{mode}");
            assert_eq!(term.backend.read().get_cursor().col, 4, "{mode}");
        }
        assert!(pushed_lines(&term).is_empty());
    }

    fn run_no_half_characters<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        for seq in ["\x1b[P", "\x1b[@", "\x1b[X", "x"] {
            term.write_input(format!("\x1b[H\x1b[2J한글ab\x1b[1;2H{seq}").as_bytes())
                .unwrap();
            let backend = term.backend.read();
            for row in [backend.get_screen_line(0), backend.get_screen_rows_batch(0, 1).remove(0)] {
                assert_eq!(row.len(), 20);
                let broken = row.windows(2).any(|w| w[0].width > 1 && w[1].width != 0);
                assert!(!broken, "{seq:?}: {row:?}");
            }
        }
    }

    /// The text before each prompt that is still known, by the line it is in.
    fn prompt_rows<B: BackendExt + Send + Sync + 'static>(term: &Term<B>) -> Vec<(i64, u16)> {
        term.line_origin();
        let first = term.event_channel.sender().scrolled_lines();
        term.prompts().into_iter().map(|(line, col)| (line - first, col)).collect()
    }

    fn run_prompts_leave_with_their_rows<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.resize(6, 20).unwrap();
        let prompt = "\x1b]133;A\x07$ \x1b]133;B\x07";
        term.write_input(format!("{prompt}a\r\nx\r\n{prompt}b\r\n{prompt}c").as_bytes()).unwrap();
        assert_eq!(prompt_rows(&term), [(0, 2), (2, 2), (3, 2)]);
        // Rows inserted above, and one deleted.
        term.write_input(b"\x1b[2;1H\x1b[2L").unwrap();
        assert_eq!(prompt_rows(&term), [(0, 2), (4, 2), (5, 2)]);
        term.write_input(b"\x1b[M").unwrap();
        assert_eq!(prompt_rows(&term), [(0, 2), (3, 2), (4, 2)]);
        // The rest of the screen, but not the prompt that the cursor is behind.
        term.write_input(b"\x1b[4;3H\x1b[J").unwrap();
        assert_eq!(prompt_rows(&term), [(0, 2), (3, 2)]);
        // Text that scrolls between margins, below the first prompt.
        term.write_input(b"\x1b[2;6r\x1b[6;1Hq\r\n1\x1b[r\x1b[H").unwrap();
        assert_eq!(prompt_rows(&term), [(0, 2), (2, 2)]);
        // All of it, by a program that prints no prompt.
        term.write_input(b"\x1b[H\x1b[2Jtop").unwrap();
        assert!(prompt_rows(&term).iter().all(|&(row, _)| row < 0));
    }

    fn run_prompts_without_history<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 0).unwrap();
        term.write_input(b"\x1b]133;A\x07$ \x1b]133;B\x07a\r\n1\r\n2\r\n3\r\n4\r\n5").unwrap();
        assert_eq!(prompt_rows(&term), []);
    }

    fn run_wrapped_prompts_after_much_output<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.resize(5, 20).unwrap();
        // More lines than are remembered to follow a new width, some of two rows.
        for _ in 0..70 {
            term.write_input(format!("{}\r\n", "y".repeat(25)).repeat(5).as_bytes()).unwrap();
            term.write_input("x\r\n".repeat(995).as_bytes()).unwrap();
        }
        let prompt = format!("\x1b]133;A\x07{}\x1b]133;B\x07", "p".repeat(24));
        term.write_input(format!("{prompt}a\r\nout\r\n{prompt}b").as_bytes()).unwrap();
        assert_eq!(prompt_rows(&term), [(1, 4), (4, 4)]);
        for (cols, col) in [(40, 24), (20, 4), (30, 24), (10, 4), (20, 4)] {
            term.resize(5, cols).unwrap();
            let rows = prompt_rows(&term);
            let shown = screen(&term);
            assert_eq!(rows.len(), 2, "{cols}");
            let (row, at) = rows[1];
            assert_eq!(at, col, "{cols}");
            let text: Vec<char> = shown[row as usize].chars().collect();
            assert_eq!(text[at as usize], 'b', "{cols} {shown:?}");
        }
    }

    fn run_many_parameters<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        for count in [16, 17, 32, 33, 500] {
            for end in ["m", "H", "r", "h", "t"] {
                term.write_input(format!("\x1b[{}1{end}", "1;".repeat(count)).as_bytes()).unwrap();
                term.write_input(format!("\x1b[{}1{end}", "99999999999;".repeat(count)).as_bytes()).unwrap();
            }
        }
        term.write_input(b"\x1bcok").unwrap();
        assert!(screen(&term)[0].starts_with("ok"));
    }

    /// Links stay on their text when the screen gets another size.
    fn run_links_survive_sizes<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 6, 20, 100).unwrap();
        let link = |uri: &str, text: &str| format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\");
        let links = |term: &Term<B>| -> Vec<(i64, u16, u16, String, String)> {
            let (start, spans) = term.visible_links(true).unwrap_or_default();
            let mut links: Vec<_> = spans
                .into_iter()
                .map(|(line, s, _)| (line - start, s.col, s.end_col, s.text, s.uri))
                .collect();
            links.sort();
            links
        };
        let span = |row, col, end, text: &str, uri: &str| {
            (row, col, end, text.to_string(), uri.to_string())
        };
        // What Emacs does after a redraw: the buffer holds the lines that scrolled.
        let sync = |term: &mut Term<B>, scrolled: &mut i64| {
            let mut held = term.renderer.lock().screen_start_line() - 1;
            let mut change = 0i64;
            for event in term.drain_render_events() {
                change += match event {
                    TermEvent::ScrollbackPush(_) => 1,
                    TermEvent::ScrollbackPushBatch(lines) => lines.len() as i64,
                    TermEvent::ScrollbackPop(count) => -(count as i64),
                    TermEvent::ScrollbackClear => -(held + change),
                    _ => 0,
                };
            }
            *scrolled += change;
            held = (held + change).max(0);
            term.renderer.lock().sync_scrollback_window(held, 0, 0, 6);
        };
        let (a, b) = ("http://a", "http://b");
        let ko = "\u{b9c1}\u{d06c}\u{c785}\u{b2c8}\u{b2e4}";
        let input = format!("see {} \u{d55c}\u{ae00} {}\r\n$ ", link(a, "abcdefghij"), link(b, ko));
        let mut scrolled = 0;
        term.write_input(input.as_bytes()).unwrap();
        sync(&mut term, &mut scrolled);
        let wide = [span(0, 4, 14, "abcdefghij", a), span(1, 0, 10, ko, b)];
        assert_eq!(links(&term), wide);
        // Another height.
        term.resize(4, 20).unwrap();
        sync(&mut term, &mut scrolled);
        assert_eq!(links(&term), wide);
        term.resize(6, 20).unwrap();
        sync(&mut term, &mut scrolled);
        assert_eq!(links(&term), wide);
        for is_hidden in [false, true] {
            // Narrower, wider and back, also behind the alternate screen.
            for (cols, expected) in [
                (10, vec![span(0, 4, 10, "abcdef", a), span(1, 0, 4, "ghij", a), span(2, 0, 10, ko, b)]),
                (40, vec![span(0, 4, 14, "abcdefghij", a), span(0, 20, 30, ko, b)]),
                (20, wide.to_vec()),
            ] {
                if is_hidden {
                    term.write_input(b"\x1b[?1049h").unwrap();
                }
                term.resize(6, cols).unwrap();
                if is_hidden {
                    term.write_input(b"\x1b[?1049l").unwrap();
                }
                sync(&mut term, &mut scrolled);
                // A line that scrolled is above the screen.
                let expected: Vec<_> = expected
                    .iter()
                    .map(|(row, col, end, text, uri)| (row - scrolled, *col, *end, text.clone(), uri.clone()))
                    .collect();
                assert_eq!(links(&term), expected, "{cols} {is_hidden}");
            }
        }
        // Text that is written over still loses its link.
        term.write_input(b"\x1b[1;6HX").unwrap();
        let links = links(&term);
        assert!(!links.iter().any(|link| link.4 == b), "{links:?}");
    }

    /// Links stay on their exact text across resizes with wide characters,
    /// spaces at wrap boundaries, and after clearing scrollback.
    fn run_links_follow_wide_text_and_spaces<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 6, 20, 100).unwrap();
        let link = |uri: &str, text: &str| format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\");
        let sync = |term: &mut Term<B>, scrolled: &mut i64, history: &mut Vec<crate::scrollback::ScrollbackLine>| {
            let mut held = term.renderer.lock().screen_start_line() - 1;
            let mut change = 0i64;
            for event in term.drain_render_events() {
                match event {
                    TermEvent::ScrollbackPush(line) => {
                        history.push(line);
                        change += 1;
                    }
                    TermEvent::ScrollbackPushBatch(lines) => {
                        change += lines.len() as i64;
                        history.extend(lines);
                    }
                    TermEvent::ScrollbackPop(count) => {
                        let left = history.len().saturating_sub(count);
                        history.truncate(left);
                        change -= count as i64;
                    }
                    TermEvent::ScrollbackClear => {
                        history.clear();
                        change -= held + change;
                    }
                    _ => {}
                }
            }
            *scrolled += change;
            held = (held + change).max(0);
            term.renderer.lock().sync_scrollback_window(held, 0, 0, 6);
        };
        let row_text_at = |term: &Term<B>, history: &[crate::scrollback::ScrollbackLine], rel_row: i64, col: u16| -> String {
            let cells = if rel_row < 0 {
                let idx = history.len() as i64 + rel_row;
                if idx < 0 || idx as usize >= history.len() {
                    return String::new();
                }
                history[idx as usize].cells.clone()
            } else {
                term.backend.read().get_screen_line(rel_row as u16)
            };
            if cells.get(col as usize).is_some_and(|cell| cell.width == 0) {
                return "<wide-continuation>".to_string();
            }
            let text: String = cells
                .iter()
                .skip(col as usize)
                .flat_map(|cell| {
                    if cell.width == 0 {
                        &[][..]
                    } else if cell.char_count == 0 {
                        &[' '][..]
                    } else {
                        &cell.chars[..(cell.char_count as usize).min(cell.chars.len())]
                    }
                })
                .filter(|&&c| c != '\0')
                .collect();
            text.trim_end().to_string()
        };
        let check_links = |term: &Term<B>,
                           history: &[crate::scrollback::ScrollbackLine],
                           expected: &[(&str, &str)],
                           exact_spans: bool,
                           label: &str| {
            let (start, spans) = term.visible_links(true).unwrap_or_default();
            let mut sorted: Vec<_> = spans
                .into_iter()
                .map(|(line, s, _)| (line - start, s.col, s.end_col, s.text, s.uri))
                .collect();
            sorted.sort();
            for &(row, col, _end, ref text, ref uri) in &sorted {
                assert!(
                    !text.ends_with(' '),
                    "{label}: trailing space in span {text:?} for {uri} at ({row},{col})"
                );
                let actual = row_text_at(term, history, row, col);
                assert!(
                    actual.starts_with(text.as_str()),
                    "{label}: span {text:?} for {uri} at ({row},{col}) does not match row text {actual:?} (all spans: {sorted:?})"
                );
            }
            for &(uri, want_chars) in expected {
                let matching: Vec<_> = sorted.iter().filter(|s| s.4 == uri).collect();
                if exact_spans {
                    assert_eq!(
                        matching.len(),
                        1,
                        "{label}: expected single intact span for {uri}, got {matching:?}"
                    );
                    assert_eq!(
                        matching[0].3, want_chars,
                        "{label}: exact span text mismatch for {uri}: {matching:?}"
                    );
                } else {
                    let got: String = matching
                        .iter()
                        .map(|s| s.3.as_str())
                        .collect::<Vec<_>>()
                        .join("");
                    let got_nospace: String = got.chars().filter(|c| *c != ' ').collect();
                    let want_nospace: String = want_chars.chars().filter(|c| *c != ' ').collect();
                    assert_eq!(
                        got_nospace, want_nospace,
                        "{label}: link {uri} text mismatch (spans: {sorted:?})"
                    );
                }
            }
        };

        let mut scrolled = 0;
        let mut history = Vec::new();
        // 1. Wide character BEFORE a link on narrowing and widening.
        let input = format!("1234567\u{ac00}{}\r\n", link("http://a", "LINK"));
        // 2. Pure Korean link narrowed to odd widths and widened back.
        let ko = "\u{b9c1}\u{d06c}\u{c785}\u{b2c8}\u{b2e4}";
        let input2 = format!("{}\r\n", link("http://ko", ko));
        // 3. Links containing spaces that fall on wrap boundaries (must rejoin intact on widen).
        let input3 = format!("{}\r\n{}\r\n$ ", link("http://sp", "hello world"), link("http://sp3", "a   b"));
        term.write_input(format!("{input}{input2}{input3}").as_bytes()).unwrap();
        sync(&mut term, &mut scrolled, &mut history);
        let expected = [
            ("http://a", "LINK"),
            ("http://ko", ko),
            ("http://sp", "hello world"),
            ("http://sp3", "a   b"),
        ];
        check_links(&term, &history, &expected, true, "initial 20");
        for cols in [8, 20, 7, 20, 6, 20, 2, 20, 16, 5, 11, 20] {
            term.resize(6, cols).unwrap();
            sync(&mut term, &mut scrolled, &mut history);
            check_links(&term, &history, &expected, cols == 20, &format!("cols={cols}"));
        }

        // Push the links into scrollback, then resize again (exercises
        // EventSender::wrapped_lines / WrappedRow::from_cells on history lines).
        term.write_input(b"p1\r\np2\r\np3\r\np4\r\np5\r\np6\r\n").unwrap();
        sync(&mut term, &mut scrolled, &mut history);
        assert!(scrolled > 0, "expected links to scroll into scrollback");
        for cols in [8, 7, 6, 20] {
            term.resize(6, cols).unwrap();
            sync(&mut term, &mut scrolled, &mut history);
            check_links(&term, &history, &expected, cols == 20, &format!("scrollback cols={cols}"));
        }

        // Starting narrow at width 8 (where wezterm places wide char in col 7
        // while other backends wrap it), then widening to 20.
        term.resize(6, 8).unwrap();
        sync(&mut term, &mut scrolled, &mut history);
        let narrow_input = format!("1234567\u{ac00}{}\r\n$ ", link("http://w", "WIDE"));
        term.write_input(narrow_input.as_bytes()).unwrap();
        sync(&mut term, &mut scrolled, &mut history);
        let expected_with_narrow = [
            ("http://a", "LINK"),
            ("http://ko", ko),
            ("http://sp", "hello world"),
            ("http://sp3", "a   b"),
            ("http://w", "WIDE"),
        ];
        check_links(&term, &history, &expected_with_narrow, false, "written at cols=8");
        term.resize(6, 20).unwrap();
        sync(&mut term, &mut scrolled, &mut history);
        check_links(&term, &history, &expected_with_narrow, true, "widened 8->20");
    }

    /// Open OSC 8 links resized mid-link must neither drop characters nor
    /// swallow adjacent plain text.
    fn run_open_links_survive_resize<B: BackendExt + Send + Sync + 'static>(
        new_backend: impl Fn(u16, u16) -> B,
    ) {
        let collect = |term: &Term<B>| -> Vec<(String, String)> {
            let (_, spans) = term.visible_links(true).unwrap_or_default();
            let mut v: Vec<_> = spans
                .into_iter()
                .map(|(line, s, _)| (line, s.col, s.text, s.uri))
                .collect();
            v.sort();
            v.into_iter().map(|(_, _, text, uri)| (text, uri)).collect()
        };

        // Case 1A: open link ends at right margin after resize.
        let mut t = Term::with_scrollback(new_backend(8, 20), 8, 20, 100).unwrap();
        t.write_input(b"12345678901234567890\r\n\r\n\r\n\r\n\r\n\x1b]8;;http://r5\x1b\\AB").unwrap();
        t.resize(8, 4).unwrap();
        t.write_input(b"CD\x1b]8;;\x1b\\\r\n").unwrap();
        let got = collect(&t);
        let joined: String = got.iter().filter(|(_, u)| u == "http://r5").map(|(s, _)| s.as_str()).collect();
        assert_eq!(joined, "ABCD", "case 1A: {got:?}");

        // Case 1B: open link ends at exact new width, then closes with no more text.
        let mut t = Term::with_scrollback(new_backend(8, 20), 8, 20, 100).unwrap();
        t.write_input(b"12\x1b]8;;http://open\x1b\\ABCD").unwrap();
        t.resize(8, 6).unwrap();
        t.write_input(b"\x1b]8;;\x1b\\\r\n").unwrap();
        assert_eq!(collect(&t), [("ABCD".to_string(), "http://open".to_string())], "case 1B");

        // Case 2: empty open link at col == new_cols must not swallow preceding plain text.
        let mut t = Term::with_scrollback(new_backend(8, 20), 8, 20, 100).unwrap();
        t.write_input(b"123456\x1b]8;;http://open\x1b\\").unwrap();
        t.resize(8, 6).unwrap();
        t.write_input(b"LINK\x1b]8;;\x1b\\\r\n").unwrap();
        assert_eq!(collect(&t), [("LINK".to_string(), "http://open".to_string())], "case 2");

        // Case 3: pending-wrap open link at bottom row must not turn preceding rows into links.
        let mut t = Term::with_scrollback(new_backend(4, 10), 4, 10, 100).unwrap();
        t.write_input(b"1234567890\r\nAAA\r\nBBB\r\n0123456789\x1b]8;;http://last\x1b\\").unwrap();
        t.resize(4, 5).unwrap();
        t.write_input(b"LINK\x1b]8;;\x1b\\\r\n").unwrap();
        assert_eq!(collect(&t), [("LINK".to_string(), "http://last".to_string())], "case 3");

        // Case 4: pending-wrap open link on a row that wraps to a shorter tail keeps its start.
        let mut t = Term::with_scrollback(new_backend(8, 8), 8, 8, 100).unwrap();
        t.write_input(b"12345678\x1b]8;;http://open\x1b\\").unwrap();
        t.resize(8, 5).unwrap();
        t.write_input(b"LINK\x1b]8;;\x1b\\\r\n").unwrap();
        let got = collect(&t);
        let joined: String = got.iter().filter(|(_, u)| u == "http://open").map(|(s, _)| s.as_str()).collect();
        assert_eq!(joined, "LINK", "case 4: {got:?}");

        // Case 5: open link suspended right after a trailing space before resize must
        // merge back into one spaced span ("hello world"), not two disjoint spans.
        let mut t = Term::with_scrollback(new_backend(4, 20), 4, 20, 100).unwrap();
        t.write_input(b"\x1b]8;;http://sp\x1b\\hello ").unwrap();
        t.resize(4, 25).unwrap();
        t.write_input(b"world\x1b]8;;\x1b\\").unwrap();
        let (_, spans) = t.visible_links(true).unwrap_or_default();
        let got: Vec<_> = spans
            .into_iter()
            .filter(|(_, s, _)| s.uri == "http://sp")
            .map(|(_, s, _)| (s.col, s.text))
            .collect();
        assert_eq!(got, [(0, "hello world".to_string())], "case 5 trailing space merge: {got:?}");
    }

    fn apply_scrollback_events<B: BackendExt + Send + Sync + 'static>(term: &Term<B>) {
        let mut sb = term.scrollback.write();
        for ev in term.drain_render_events() {
            match ev {
                TermEvent::ScrollbackPush(line) => sb.push(line),
                TermEvent::ScrollbackPushBatch(lines) => {
                    for line in lines {
                        sb.push(line);
                    }
                }
                TermEvent::ScrollbackPop(count) => {
                    for _ in 0..count {
                        sb.pop_newest();
                    }
                }
                TermEvent::ScrollbackClear => sb.clear(),
                _ => {}
            }
        }
    }

    /// CSI 3 J inside the alternate screen followed by a resize and alt-screen exit
    /// must not misalign main-screen links or re-push cleared scrollback lines.
    fn run_alt_screen_csi3j_resize_keeps_main_links<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 10, 100).unwrap();
        let link = |uri: &str, text: &str| format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\");
        term.write_input(format!("h1\r\nh2\r\nh3\r\nh4\r\nab{}\r\n$ ", link("http://m", "MAIN")).as_bytes()).unwrap();
        apply_scrollback_events(&term);
        term.write_input(b"\x1b[?1049h\x1b[3J").unwrap();
        apply_scrollback_events(&term);
        term.resize(4, 20).unwrap();
        term.write_input(b"\x1b[?1049l").unwrap();
        apply_scrollback_events(&term);
        assert_eq!(
            term.scrollback_len(),
            0,
            "alt-screen CSI 3 J must not re-push cleared scrollback after exiting alt screen"
        );
        let (start, spans) = term.visible_links(true).unwrap_or_default();
        let found: Vec<_> = spans
            .into_iter()
            .filter(|(_, s, _)| s.uri == "http://m")
            .map(|(line, s, _)| (line - start, s.col, s.text))
            .collect();
        assert_eq!(found.len(), 1, "alt-screen CSI 3 J + resize: {found:?}");
        let (row, col, text) = &found[0];
        assert!(*row >= 0 && *row < 4, "link row out of screen bounds: {found:?}");
        assert_eq!((*col, text.as_str()), (2, "MAIN"), "alt-screen CSI 3 J + resize");
        let screen_line = term.backend.read().get_screen_line(*row as u16);
        let actual: String = screen_line
            .iter()
            .skip(*col as usize)
            .flat_map(|c| {
                if c.width == 0 {
                    &[][..]
                } else if c.char_count == 0 {
                    &[' '][..]
                } else {
                    &c.chars[..(c.char_count as usize).min(c.chars.len())]
                }
            })
            .filter(|&&c| c != '\0')
            .collect();
        assert!(
            actual.starts_with("MAIN"),
            "link at screen row {row}, col {col} does not match screen text {actual:?}"
        );
    }

    /// Clearing scrollback after a wrapped row scrolled off must not corrupt
    /// subsequent link reflows on resize.
    fn run_scrollback_clear_resets_layout<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 10, 100).unwrap();
        let link = |uri: &str, text: &str| format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\");
        // Push a wrapped row ("0123456789" -> "ABCDEF") so that the wrapped row
        // lands as the very last line in scrollback right before CSI 3 J.
        term.write_input(b"1\r\n2\r\n3\r\n0123456789ABCDEF\r\n\r\n\r\n").unwrap();
        let _ = term.drain_render_events();
        // Clear scrollback (CSI 3 J) + screen (CSI 2 J) + home cursor.
        term.write_input(b"\x1b[3J\x1b[2J\x1b[H").unwrap();
        let _ = term.drain_render_events();
        term.renderer.lock().sync_scrollback_window(0, 0, 0, 4);
        // Write a link on the new row 0 and resize.
        let input = format!("ab{}\r\n$ ", link("http://cl", "AFTER"));
        term.write_input(input.as_bytes()).unwrap();
        let _ = term.drain_render_events();
        for cols in [6, 20, 10] {
            term.resize(4, cols).unwrap();
            let _ = term.drain_render_events();
            let (start, spans) = term.visible_links(true).unwrap_or_default();
            let mut found: Vec<_> = spans
                .into_iter()
                .filter(|(_, s, _)| s.uri == "http://cl")
                .map(|(line, s, _)| (line - start, s.col, s.text))
                .collect();
            found.sort();
            let joined: String = found.iter().map(|s| s.2.as_str()).collect();
            assert_eq!(joined, "AFTER", "cols={cols}: {found:?}");
            for &(row, col, ref text) in &found {
                assert!(row >= 0, "cols={cols}: negative row {found:?}");
                let line = term.backend.read().get_screen_line(row as u16);
                let actual: String = line
                    .iter()
                    .skip(col as usize)
                    .flat_map(|c| {
                        if c.width == 0 {
                            &[][..]
                        } else if c.char_count == 0 {
                            &[' '][..]
                        } else {
                            &c.chars[..(c.char_count as usize).min(c.chars.len())]
                        }
                    })
                    .filter(|&&c| c != '\0')
                    .collect();
                assert!(
                    actual.starts_with(text.as_str()),
                    "cols={cols}: link {text:?} at ({row},{col}) mismatches screen {actual:?}"
                );
            }
        }
    }

    fn run_links_on_the_alternate_screen<B: BackendExt + Send + Sync + 'static>(backend: B) {
        let mut term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        let link = |uri: &str, text: &str| format!("\x1b]8;;{uri}\x1b\\{text}\x1b]8;;\x1b\\");
        let links = |term: &Term<B>| -> Vec<(i64, u16, u16, String, String)> {
            let (start, spans) = term.visible_links(false).unwrap_or_default();
            spans.into_iter().map(|(line, s, _)| (line - start, s.col, s.end_col, s.text, s.uri)).collect()
        };
        let span = |row, col, end, text: &str, uri: &str| (row, col, end, text.to_string(), uri.to_string());
        term.write_input(format!("{}\r\n", link("http://main", "main")).as_bytes()).unwrap();
        term.write_input(format!("\x1b[?1049h\x1b[H.{}{}", link("http://a", "one \x1b[31mtwo\x1b[m"), link("http://b", "한글")).as_bytes())
            .unwrap();
        term.write_input(b" x\r\n\x1b[KZ").unwrap();
        assert_eq!(links(&term), [span(0, 1, 8, "one two", "http://a"), span(0, 8, 12, "한글", "http://b")]);
        // Rows that move take them along, and other text ends them.
        term.write_input(b"\x1b[H\x1b[2L\x1b[3;5HX\x1b[3;9H\x1b[K").unwrap();
        assert_eq!(links(&term), [span(2, 1, 4, "one", "http://a"), span(2, 5, 8, "two", "http://a")]);
        // One that stays open does not reach the main screen, nor the next program.
        term.write_input(b"\x1b[2J\x1b[H\x1b]8;;http://c\x1b\\open").unwrap();
        assert_eq!(links(&term), [span(0, 0, 4, "open", "http://c")]);
        term.write_input(b"\x1b[?1049lplain").unwrap();
        assert_eq!(links(&term), [span(0, 0, 4, "main", "http://main")]);
        term.write_input(b"\x1b[?1049h\x1b[2J\x1b[Hplain").unwrap();
        assert_eq!(links(&term), []);
        // One that cannot be shown ends the one before.
        let long = format!("http://{}", "x".repeat(5000));
        term.write_input(format!("\x1b[2J\x1b[H\x1b]8;;http://a\x1b\\a\x1b]8;;{long}\x1b\\b{}", link("http://s/;x=1;y", "c")).as_bytes())
            .unwrap();
        assert_eq!(links(&term), [span(0, 0, 1, "a", "http://a"), span(0, 2, 3, "c", "http://s/;x=1;y")]);
        term.write_input(b"\x1b[2J\x1b[H\x1b]8;;http://a\x1b\\a\x1b]8;;http://\xff\x1b\\b").unwrap();
        assert_eq!(links(&term), [span(0, 0, 1, "a", "http://a")]);
        // A saved cursor has no link of its own.
        for (save, restore) in [("\x1b7", "\x1b8"), ("\x1b[s", "\x1b[u"), ("\x1b[?1048h", "\x1b[?1048l")] {
            let input = format!("\x1b[2J\x1b[H\x1b]8;;http://a\x1b\\a{save}\x1b]8;;\x1b\\b{restore}\x1b[2;1Hplain");
            term.write_input(input.as_bytes()).unwrap();
            assert_eq!(links(&term), [span(0, 0, 1, "a", "http://a")], "{save:?}");
            let input = format!("\x1b[2J\x1b[H{save}\x1b]8;;http://a\x1b\\a{restore}\x1b[2;1Hb\x1b]8;;\x1b\\");
            term.write_input(input.as_bytes()).unwrap();
            assert_eq!(links(&term), [span(0, 0, 1, "a", "http://a"), span(1, 0, 1, "b", "http://a")], "{save:?}");
        }
        term.write_input(b"\x1b[2J\x1b[Hplain").unwrap();
        // More links than a backend can count.
        for i in 0..3000 {
            term.write_input(format!("\x1b[H{}", link(&format!("http://{i}"), "n")).as_bytes()).unwrap();
        }
        assert_eq!(links(&term), [span(0, 0, 1, "n", "http://2999")]);
        // Nor do rows that come back get links of others.
        let rows: Vec<_> = (0..4).map(|i| link(&format!("http://row{i}"), &format!("row{i}"))).collect();
        term.write_input(format!("\x1b[2J\x1b[H{}", rows.join("\r\n")).as_bytes()).unwrap();
        term.resize(2, 20).unwrap();
        for i in 0..3000 {
            term.write_input(format!("\x1b[H\x1b[K{}", link(&format!("http://n{i}"), "n")).as_bytes()).unwrap();
        }
        term.resize(4, 30).unwrap();
        for (_, _, _, text, uri) in links(&term) {
            assert!(uri == format!("http://{text}") || (text == "n" && uri == "http://n2999"), "{text} {uri}");
        }
        term.write_input(b"\x1b[?1049l").unwrap();
        // On the main screen, a link that cannot be followed ends the one before.
        term.write_input(b"\x1bc\x1b]8;;http://a\x1b\\one\x1b[1;4r\x1b]8;;http://b\x1b\\two\x1b]8;;\x1b\\").unwrap();
        assert!(links(&term).iter().all(|link| !link.3.contains("two")), "{:?}", links(&term));
    }

    /// Needs the version of libvterm-rs that Cargo.toml has.
    #[cfg(feature = "backend-libvtermrs")]
    #[test]
    fn libvtermrs_links_only_text_that_is_linked() {
        use crate::backend::libvtermrs::LibvtermrsBackend;
        let mut backend = LibvtermrsBackend::new(2, 4).unwrap();
        backend.process_input(b"q").unwrap();
        backend.set_link(1).unwrap();
        backend.process_input("\u{301}w".as_bytes()).unwrap();
        assert_eq!(backend.row_links(0), [0, 1, 0, 0]);
        backend.process_input(b"\x1b#8").unwrap();
        assert_eq!(backend.row_links(0), [0; 4]);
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
                #[test]
                fn invalid_margins() {
                    run_invalid_margins(new());
                }
                #[test]
                fn margins_home_cursor() {
                    run_margins_home_cursor(new());
                }
                #[test]
                fn huge_cursor_moves() {
                    run_huge_cursor_moves(new());
                }
                #[test]
                fn shrink_keeps_newest_lines() {
                    run_shrink_keeps_newest_lines(new());
                }
                #[test]
                fn wide_lines_survive_widths() {
                    run_wide_lines_survive_widths(new());
                }
                #[test]
                fn links_survive_sizes() {
                    run_links_survive_sizes(new());
                }
                #[test]
                fn links_follow_wide_text_and_spaces() {
                    run_links_follow_wide_text_and_spaces(new());
                }
                #[test]
                fn open_links_survive_resize() {
                    run_open_links_survive_resize(|r, c| <$ty>::new(r, c).unwrap());
                }
                #[test]
                fn alt_screen_csi3j_resize_keeps_main_links() {
                    run_alt_screen_csi3j_resize_keeps_main_links(new());
                }
                #[test]
                fn scrollback_clear_resets_layout() {
                    run_scrollback_clear_resets_layout(new());
                }
                #[test]
                fn superscript_wraps() {
                    run_superscript_wraps(new());
                }
                #[test]
                fn growth_joins_cut_lines() {
                    run_growth_joins_cut_lines(new());
                }
                #[test]
                fn growth_brings_lines_back() {
                    run_growth_brings_lines_back(new());
                }
                #[test]
                fn shrink_drops_blank_rows_first() {
                    run_shrink_drops_blank_rows_first(new());
                }
                #[test]
                fn redraw_adds_no_history() {
                    run_redraw_adds_no_history(new());
                }
                #[test]
                fn erase_in_synchronized_update() {
                    run_erase_in_synchronized_update(new());
                }
                #[test]
                fn soft_reset_ends_insert_mode() {
                    run_soft_reset_ends_insert_mode(new());
                }
                #[test]
                fn status_line_keeps_history() {
                    run_status_line_keeps_history(new());
                }
                #[test]
                fn color_change_after_full_row() {
                    run_color_change_after_full_row(new());
                }
                #[test]
                fn alt_screen_modes() {
                    run_alt_screen_modes(new());
                }
                #[test]
                fn no_half_characters() {
                    run_no_half_characters(new());
                }

                #[test]
                fn prompts_leave_with_their_rows() {
                    run_prompts_leave_with_their_rows(new());
                }

                #[test]
                fn prompts_without_history() {
                    run_prompts_without_history(new());
                }

                #[test]
                fn wrapped_prompts_after_much_output() {
                    run_wrapped_prompts_after_much_output(new());
                }

                #[test]
                fn many_parameters() {
                    run_many_parameters(new());
                }

                #[test]
                fn links_on_the_alternate_screen() {
                    run_links_on_the_alternate_screen(new());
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

    #[cfg(feature = "backend-libvtermrs")]
    #[test]
    fn libvtermrs_width_change_keeps_history() {
        run_width_change_keeps_history(
            crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).unwrap(),
        );
    }

    #[test]
    fn rewrap_joins_and_splits_lines() {
        let line = |text: &str, wrapped| {
            let mut cells = Vec::new();
            for c in text.chars() {
                let mut cell = crate::backend::Cell::new(c);
                cell.width = if c > '\u{1100}' { 2 } else { 1 };
                let wide = cell.width == 2;
                cells.push(cell);
                if wide {
                    let mut tail = crate::backend::Cell::new('\0');
                    tail.width = 0;
                    cells.push(tail);
                }
            }
            ScrollbackLine { cells, wrapped }
        };
        let rewrap = |lines: Vec<ScrollbackLine>, cols| -> Vec<(String, bool)> {
            crate::scrollback::rewrap(lines, cols)
                .into_iter()
                .map(|l| {
                    let written = l.cells.iter().filter(|c| c.width > 0 && c.char_count > 0);
                    (written.map(|c| c.char()).collect::<String>(), l.wrapped)
                })
                .collect()
        };
        let row = |text: &str, wrapped| (text.to_string(), wrapped);
        assert_eq!(
            rewrap(vec![line("abcd", true), line("ef", false), line("g", false)], 3),
            [row("abc", true), row("def", false), row("g", false)]
        );
        assert_eq!(
            rewrap(vec![line("한글", true), line("한", false), line("", false)], 5),
            [row("한글", true), row("한", false), row("", false)]
        );
        // Columns left free before wide characters do not become text.
        let narrow = crate::scrollback::rewrap(vec![line("a한글한", false)], 2);
        assert_eq!(rewrap(crate::scrollback::rewrap(narrow, 3), 8), [row("a한글한", false)]);
        assert_eq!(rewrap(vec![line("abcd", true)], 3), [row("abc", true), row("d", true)]);
        assert_eq!(rewrap(vec![line("abcd", true)], 2), [row("ab", true), row("cd", true)]);
    }

    #[cfg(feature = "backend-wezterm")]
    #[test]
    fn wezterm_width_change_keeps_history() {
        run_width_change_keeps_history(crate::backend::wezterm::WeztermBackend::new(4, 20).unwrap());
    }
    #[cfg(feature = "backend-ghostty")]
    #[test]
    fn ghostty_width_change_keeps_history() {
        run_width_change_keeps_history(crate::backend::ghostty::GhosttyBackend::new(4, 20).unwrap());
    }
    #[cfg(feature = "backend-alacritty")]
    #[test]
    fn alacritty_width_change_keeps_history() {
        run_width_change_keeps_history(crate::backend::alacritty::AlacrittyBackend::new(4, 20).unwrap());
    }

    #[cfg(feature = "backend-libvtermrs")]
    #[test]
    fn libvtermrs_rewraps_history_beyond_1000_lines() {
        let backend = crate::backend::libvtermrs::LibvtermrsBackend::new(24, 80).unwrap();
        let mut term = Term::with_scrollback(backend, 24, 80, 5000).unwrap();
        let mut input = String::new();
        for i in 0..1200 {
            let line = format!("L{i:04}-{}", "x".repeat(45));
            assert_eq!(line.len(), 51);
            input.push_str(&line);
            input.push_str("\r\n");
        }
        term.write_input(input.as_bytes()).unwrap();
        apply_scrollback_events(&term);
        assert!(
            term.scrollback_len() >= 1150,
            "expected >1150 scrollback lines, got {}",
            term.scrollback_len()
        );

        // Narrowing to 40 columns must rewrap every scrollback line, including lines older than 1000.
        term.resize(24, 40).unwrap();
        apply_scrollback_events(&term);
        let sb_len = term.scrollback_len();
        let wide_rows: Vec<_> = (0..sb_len)
            .filter_map(|i| {
                let line = term.scrollback.read().get_line(i)?;
                (line.cells.len() > 40).then_some((i, line.cells.len()))
            })
            .collect();
        assert!(
            wide_rows.is_empty(),
            "found {} scrollback rows wider than 40 cols after resize (sample: {:?})",
            wide_rows.len(),
            &wide_rows[..wide_rows.len().min(5)]
        );
        assert!(
            sb_len >= 2300,
            "expected 1170+ wrapped 51-char lines (~2340 rows) in scrollback, got {sb_len}"
        );

        // Widening back to 80 columns must rejoin every previously wrapped line.
        term.resize(24, 80).unwrap();
        apply_scrollback_events(&term);
        let after_len = term.scrollback_len();
        let still_wrapped: usize = (0..after_len)
            .filter(|&i| term.scrollback.read().get_line(i).is_some_and(|l| l.wrapped))
            .count();
        assert_eq!(
            still_wrapped, 0,
            "widening back to 80 cols must rejoin all 51-char lines, found {still_wrapped} still wrapped out of {after_len}"
        );
    }

    #[cfg(feature = "backend-libvtermrs")]
    #[test]
    fn direct_clear_scrollback_forgets_old_links_and_prompts() {
        // 1. PTY CSI 3 J forgets scrollback links and prompts while keeping main-screen ones.
        let backend = crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).unwrap();
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(
            b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]8;;http://old\x1b\\OLD\x1b]8;;\x1b\\\r\n2\r\n3\r\n4\r\n5\r\n\x1b]133;A\x07$ \x1b]133;B\x07\x1b]8;;http://new\x1b\\NEW\x1b]8;;\x1b\\",
        )
        .unwrap();
        apply_scrollback_events(&term);
        let scrolled = term.event_channel.sender().scrolled_lines();
        assert!(scrolled > 0);
        term.write_input(b"\x1b[3J").unwrap();
        apply_scrollback_events(&term);
        let (_, links) = term.visible_links(true).unwrap_or_default();
        assert!(
            !links.iter().any(|(_, s, _)| s.uri == "http://old"),
            "CSI 3 J must forget scrollback links: {links:?}"
        );
        assert!(
            links.iter().any(|(_, s, _)| s.uri == "http://new" && s.text == "NEW"),
            "CSI 3 J must keep main-screen links: {links:?}"
        );
        let _ = term.line_origin();
        let prompts = term.prompts();
        assert!(
            !prompts.is_empty() && prompts.iter().all(|&(line, _)| line >= scrolled),
            "CSI 3 J must forget scrollback prompts while keeping main-screen prompt (scrolled={scrolled}): {prompts:?}"
        );

        // 2. Direct Term::clear_scrollback() (<clear_scrollback>) also forgets them.
        let backend2 = crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).unwrap();
        let term2 = Term::with_scrollback(backend2, 4, 20, 100).unwrap();
        term2
            .write_input(
                b"\x1b]133;A\x07$ \x1b]133;B\x07\x1b]8;;http://old2\x1b\\OLD2\x1b]8;;\x1b\\\r\n2\r\n3\r\n4\r\n5\r\n",
            )
            .unwrap();
        apply_scrollback_events(&term2);
        let scrolled2 = term2.event_channel.sender().scrolled_lines();
        assert!(scrolled2 > 0);
        term2.clear_scrollback();
        let (_, links2) = term2.visible_links(true).unwrap_or_default();
        assert!(
            !links2.iter().any(|(_, s, _)| s.uri == "http://old2"),
            "Term::clear_scrollback must forget scrollback links: {links2:?}"
        );
        let _ = term2.line_origin();
        assert!(
            term2.prompts().iter().all(|&(line, _)| line >= scrolled2),
            "Term::clear_scrollback must forget scrollback prompts (scrolled={scrolled2}): {:?}",
            term2.prompts()
        );
    }

    #[cfg(feature = "backend-libvtermrs")]
    #[test]
    fn libvtermrs_narrowing_past_scrollback_cap_keeps_screen_links() {
        let backend = crate::backend::libvtermrs::LibvtermrsBackend::new(4, 80).unwrap();
        let mut term = Term::with_scrollback(backend, 4, 80, 50).unwrap();
        let mut input = String::new();
        for i in 0..40 {
            input.push_str(&format!("P{i:03}-{}", "z".repeat(46)));
            input.push_str("\r\n");
        }
        input.push_str("ab\x1b]8;;http://cap\x1b\\MAIN\x1b]8;;\x1b\\\r\n$ ");
        term.write_input(input.as_bytes()).unwrap();
        apply_scrollback_events(&term);

        // 40 scrollback lines expand to 80 (> cap 50) on narrowing; screen link must stay aligned.
        for cols in [40u16, 80u16] {
            term.resize(4, cols).unwrap();
            apply_scrollback_events(&term);
            assert!(term.scrollback_len() <= 50);
            let (start, spans) = term.visible_links(true).unwrap_or_default();
            let found: Vec<_> = spans
                .into_iter()
                .filter(|(_, s, _)| s.uri == "http://cap")
                .map(|(line, s, _)| (line - start, s.col, s.text))
                .collect();
            assert_eq!(found.len(), 1, "cols={cols}: {found:?}");
            let (row, col, text) = &found[0];
            assert!(*row >= 0 && *row < 4, "cols={cols}: row out of bounds {found:?}");
            assert_eq!((*col, text.as_str()), (2, "MAIN"), "cols={cols}: {found:?}");
            let screen_line = term.backend.read().get_screen_line(*row as u16);
            let actual: String = screen_line
                .iter()
                .skip(*col as usize)
                .flat_map(|c| {
                    if c.width == 0 {
                        &[][..]
                    } else if c.char_count == 0 {
                        &[' '][..]
                    } else {
                        &c.chars[..(c.char_count as usize).min(c.chars.len())]
                    }
                })
                .filter(|&&c| c != '\0')
                .collect();
            assert!(
                actual.starts_with("MAIN"),
                "cols={cols}: link at ({row},{col}) mismatches screen {actual:?}"
            );
        }
    }

    #[cfg(feature = "backend-libvtermrs")]
    #[test]
    fn kitty_commands_with_an_id_get_a_reply() {
        let backend = crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).unwrap();
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        let mut reply = |keys: &str| {
            let input = format!("\x1b_Gf=24,s=1,v=1,{keys};AAAA\x1b\\");
            term.write_input(input.as_bytes()).unwrap();
            let events = term.drain_events();
            events
                .into_iter()
                .filter_map(|ev| match ev {
                    TermEvent::TerminalReply(reply) => Some(reply),
                    _ => None,
                })
                .collect::<String>()
        };
        assert_eq!(reply("a=p,i=5"), "\x1b_Gi=5;ENOENT:image not found\x1b\\");
        assert_eq!(reply("a=t,i=5"), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(reply("a=p,i=5"), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(reply("a=T,i=6,q=1"), "");
        assert_eq!(reply("a=T"), "");
        // An unsupported selector deletes nothing.
        assert_eq!(reply("a=d,d=C"), "");
        assert_eq!(reply("a=p,i=5"), "\x1b_Gi=5;OK\x1b\\");
        assert_eq!(reply("a=d,d=I,i=5"), "");
        assert_eq!(reply("a=p,i=5,q=1"), "\x1b_Gi=5;ENOENT:image not found\x1b\\");
        assert_eq!(reply("a=p,i=5,q=2"), "");
    }

    #[cfg(feature = "backend-libvtermrs")]
    #[test]
    fn sixel_without_colors_uses_the_vt340_palette() {
        let backend = crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).unwrap();
        let term = Term::with_scrollback(backend, 4, 20, 100).unwrap();
        term.write_input(b"\x1bPq#2~\x1b\\").unwrap();
        let events = term.drain_events();
        let Some(TermEvent::SixelImage(image)) = events.first() else {
            panic!("no image: {events:?}");
        };
        // Register 2 is red: 80%, 13%, 13%.
        assert_eq!(&image.data[..3], &[204, 33, 33]);
    }
}
