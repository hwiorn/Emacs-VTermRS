//! Shared conformance test suite executed identically against all 4 VT backends:
//! `libvtermrs`, `wezterm`, `ghostty`, and `alacritty`.
//!
//! Every backend must satisfy the same behavioral contract for rendering,
//! wide characters, scrollback ordering & wrap-around, alt-screen, resize/damage,
//! out-of-bounds safety, terminal query responses (CPR/DA1), and keyboard encoding.

#[cfg(test)]
mod conformance {
    use crate::backend::{CellAttrs, Color, Modifiers, TermKey, UnderlineStyle, VtBackend};
    use crate::event::{create_event_channel, EventSender, TermEvent};
    use crate::scrollback::ScrollbackLine;

    trait TestBackend: VtBackend {
        fn attach_events(&mut self, tx: EventSender);
    }

    #[cfg(feature = "backend-libvtermrs")]
    impl TestBackend for crate::backend::libvtermrs::LibvtermrsBackend {
        fn attach_events(&mut self, tx: EventSender) {
            self.set_event_sender(tx);
        }
    }

    #[cfg(feature = "backend-wezterm")]
    impl TestBackend for crate::backend::wezterm::WeztermBackend {
        fn attach_events(&mut self, tx: EventSender) {
            self.set_event_sender(tx);
        }
    }

    #[cfg(feature = "backend-ghostty")]
    impl TestBackend for crate::backend::ghostty::GhosttyBackend {
        fn attach_events(&mut self, tx: EventSender) {
            self.set_event_sender(tx);
        }
    }

    #[cfg(feature = "backend-alacritty")]
    impl TestBackend for crate::backend::alacritty::AlacrittyBackend {
        fn attach_events(&mut self, tx: EventSender) {
            self.set_event_sender(tx);
        }
    }

    fn drain_scrollback_strings(events: &[TermEvent]) -> Vec<String> {
        let mut out = Vec::new();
        let push_line = |line: &ScrollbackLine, dst: &mut Vec<String>| {
            let s: String = line
                .cells
                .iter()
                .filter(|c| c.width > 0)
                .map(|c| {
                    let ch = c.char();
                    if ch == '\0' { ' ' } else { ch }
                })
                .collect();
            dst.push(s.trim_end().to_string());
        };
        for ev in events {
            match ev {
                TermEvent::ScrollbackPush(line) => push_line(line, &mut out),
                TermEvent::ScrollbackPushBatch(batch) => {
                    for line in batch {
                        push_line(line, &mut out);
                    }
                }
                _ => {}
            }
        }
        out
    }

    fn read_all_output<B: VtBackend>(b: &mut B) -> Vec<u8> {
        let mut all = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = b.output_read(&mut buf);
            if n == 0 {
                break;
            }
            all.extend_from_slice(&buf[..n]);
        }
        all
    }

    fn run_basic_text_and_cursor<B: TestBackend>() {
        let mut b = B::new(24, 80).unwrap();
        b.process_input(b"Hello, World!\r\nSecond").unwrap();

        assert_eq!(b.get_screen_cell(0, 0).char(), 'H');
        assert_eq!(b.get_screen_cell(0, 12).char(), '!');
        assert_eq!(b.get_screen_cell(1, 0).char(), 'S');
        assert_eq!(b.get_screen_cell(1, 5).char(), 'd');

        let cur = b.get_cursor();
        assert_eq!(cur.row, 1);
        assert_eq!(cur.col, 6);

        assert!(!b.is_screen_eol(0, 0));
        assert!(b.is_screen_eol(0, 13));
        assert!(b.is_screen_eol(5, 0));
    }

    fn run_colors_and_attributes<B: TestBackend>() {
        let mut b = B::new(24, 80).unwrap();
        // Bold + RGB fg + RGB bg
        b.process_input(b"\x1b[1;38;2;10;20;30;48;2;40;50;60mA").unwrap();
        // Reset + indexed fg + reverse
        b.process_input(b"\x1b[0;38;5;196;7mB").unwrap();
        // Reset + curly underline + italic + strike
        b.process_input(b"\x1b[0;3;4:3;9mC").unwrap();
        // Reset to default
        b.process_input(b"\x1b[0mD").unwrap();

        let cell_a = b.get_screen_cell(0, 0);
        assert_eq!(cell_a.char(), 'A');
        assert!(cell_a.attrs.contains(CellAttrs::BOLD));
        assert_eq!(cell_a.fg, Color::Rgb(10, 20, 30));
        assert_eq!(cell_a.bg, Color::Rgb(40, 50, 60));

        let cell_b = b.get_screen_cell(0, 1);
        assert_eq!(cell_b.char(), 'B');
        assert!(cell_b.attrs.contains(CellAttrs::REVERSE));
        // Must NOT double-invert fg/bg when REVERSE flag is set
        assert_eq!(cell_b.fg, Color::Indexed(196));

        let cell_c = b.get_screen_cell(0, 2);
        assert_eq!(cell_c.char(), 'C');
        assert!(cell_c.attrs.contains(CellAttrs::ITALIC));
        assert!(cell_c.attrs.contains(CellAttrs::UNDERLINE));
        assert!(cell_c.attrs.contains(CellAttrs::STRIKE));
        assert_eq!(cell_c.underline_style, UnderlineStyle::Curly);

        let cell_d = b.get_screen_cell(0, 3);
        assert_eq!(cell_d.char(), 'D');
        assert!(cell_d.attrs.is_empty());
        assert_eq!(cell_d.fg, Color::Default);
        assert_eq!(cell_d.bg, Color::Default);
    }

    fn run_wide_chars_and_continuation<B: TestBackend>() {
        let mut b = B::new(24, 80).unwrap();
        b.process_input("가나다A".as_bytes()).unwrap();

        let row = b.get_screen_line(0);
        assert_eq!(row[0].char(), '가');
        assert_eq!(row[0].width, 2);
        assert_eq!(row[1].width, 0, "wide-char continuation cell must have width 0");

        assert_eq!(row[2].char(), '나');
        assert_eq!(row[2].width, 2);
        assert_eq!(row[3].width, 0, "wide-char continuation cell must have width 0");

        assert_eq!(row[4].char(), '다');
        assert_eq!(row[4].width, 2);
        assert_eq!(row[5].width, 0, "wide-char continuation cell must have width 0");

        assert_eq!(row[6].char(), 'A');
        assert_eq!(row[6].width, 1);

        let cur = b.get_cursor();
        assert_eq!(cur.row, 0);
        assert_eq!(cur.col, 7);
    }

    fn run_scrollback_order_and_incremental<B: TestBackend>() {
        let mut b = B::new(10, 40).unwrap();
        let ch = create_event_channel();
        b.attach_events(ch.sender());

        // Batch 1: 25 lines -> 15 lines pushed to scrollback (LINE-0000..LINE-0014)
        let mut batch1 = String::new();
        for i in 0..25 {
            batch1.push_str(&format!("LINE-{:04}\r\n", i));
        }
        b.process_input(batch1.as_bytes()).unwrap();
        let sb1 = drain_scrollback_strings(&ch.drain());
        assert!(
            sb1.len() >= 15,
            "expected at least 15 scrollback lines in batch 1, got {}",
            sb1.len()
        );
        assert_eq!(sb1[0], "LINE-0000", "scrollback must be oldest-first");
        assert_eq!(sb1[1], "LINE-0001", "scrollback must be strictly sequential");
        assert_eq!(sb1[14], "LINE-0014");

        // Batch 2: 10 more lines -> next 10 lines pushed without duplicates or reversal
        let mut batch2 = String::new();
        for i in 25..35 {
            batch2.push_str(&format!("LINE-{:04}\r\n", i));
        }
        b.process_input(batch2.as_bytes()).unwrap();
        let sb2 = drain_scrollback_strings(&ch.drain());
        assert_eq!(sb2.len(), 10, "expected exactly 10 new scrollback lines, got {:?}", sb2);
        let expected_first = format!("LINE-{:04}", sb1.len());
        let expected_last = format!("LINE-{:04}", sb1.len() + 9);
        assert_eq!(sb2[0], expected_first, "incremental scrollback must continue where batch 1 left off");
        assert_eq!(sb2[9], expected_last);
    }

    fn run_scrollback_past_history_cap<B: TestBackend>() {
        let mut b = B::new(10, 40).unwrap();
        let ch = create_event_channel();
        b.attach_events(ch.sender());

        // Push 10,050 lines in chunks of 500 to exceed typical 10,000-line ring caps
        let mut total_captured = 0usize;
        let mut last_line = String::new();
        for chunk in 0..21 {
            let mut data = String::new();
            for j in 0..500 {
                let idx = chunk * 500 + j;
                data.push_str(&format!("CAP-{:05}\r\n", idx));
            }
            b.process_input(data.as_bytes()).unwrap();
            let sb = drain_scrollback_strings(&ch.drain());
            if let Some(last) = sb.last() {
                last_line = last.clone();
            }
            total_captured += sb.len();
        }

        // 10,500 lines written to a 10-row screen => ~10,490 scrollback lines
        assert!(
            total_captured >= 10_400,
            "scrollback stopped capturing past 10,000-line cap: captured {}",
            total_captured
        );
        assert!(
            last_line.starts_with("CAP-104"),
            "last captured scrollback line should be near CAP-104xx, got '{}'",
            last_line
        );
    }

    fn run_alt_screen_toggle_and_no_duplication<B: TestBackend>() {
        let mut b = B::new(10, 40).unwrap();
        let ch = create_event_channel();
        b.attach_events(ch.sender());

        assert!(!b.is_alt_screen());

        let mut primary = String::new();
        for i in 0..20 {
            primary.push_str(&format!("PRI-{:03}\r\n", i));
        }
        b.process_input(primary.as_bytes()).unwrap();
        let sb_before = drain_scrollback_strings(&ch.drain());
        assert!(sb_before.len() >= 10);

        // Enter alt screen
        b.process_input(b"\x1b[?1049hALT SCREEN CONTENT\r\n").unwrap();
        assert!(b.is_alt_screen(), "is_alt_screen() must be true after CSI ?1049h");
        let _ = ch.drain();

        // Exit alt screen
        b.process_input(b"\x1b[?1049l").unwrap();
        assert!(!b.is_alt_screen(), "is_alt_screen() must be false after CSI ?1049l");
        let sb_after_exit = drain_scrollback_strings(&ch.drain());
        assert!(
            sb_after_exit.is_empty(),
            "exiting alt screen must NOT re-push primary scrollback (got {} duplicate lines)",
            sb_after_exit.len()
        );
    }

    fn run_resize_damage_and_scrollback_sync<B: TestBackend>() {
        let mut b = B::new(10, 40).unwrap();
        let ch = create_event_channel();
        b.attach_events(ch.sender());

        b.process_input(b"Before resize\r\n").unwrap();
        b.clear_damage();
        assert_eq!(b.get_damage().end_row, 0);

        b.resize(20, 80).unwrap();
        assert_eq!(b.get_rows(), 20);
        assert_eq!(b.get_cols(), 80);

        let dmg = b.get_damage();
        assert!(
            dmg.is_full_redraw && dmg.end_row >= 20,
            "resize() must mark full damage, got {:?}",
            dmg
        );
    }

    fn run_oob_bounds_safety<B: TestBackend>() {
        let b = B::new(10, 40).unwrap();
        let _ = b.get_screen_cell(999, 999);
        let _ = b.get_screen_line(999);
        let rows_oob = b.get_screen_rows_batch(0, 999);
        assert!(rows_oob.len() <= 10);
        let rows_rev = b.get_screen_rows_batch(8, 2);
        assert!(rows_rev.is_empty());
        assert!(b.is_screen_eol(999, 999));
    }

    fn run_terminal_query_responses<B: TestBackend>() {
        let mut b = B::new(24, 80).unwrap();
        // Move cursor to row 3, col 5 (1-based) and request CPR (CSI 6 n)
        b.process_input(b"\x1b[3;5H\x1b[6n").unwrap();
        let cpr = read_all_output(&mut b);
        let cpr_str = String::from_utf8_lossy(&cpr);
        assert_eq!(
            cpr_str, "\x1b[3;5R",
            "CPR (CSI 6 n) must return \\x1b[3;5R via output_read(), got {:?}",
            cpr_str
        );

        // Request Primary Device Attributes (CSI c)
        b.process_input(b"\x1b[c").unwrap();
        let da1 = read_all_output(&mut b);
        let da1_str = String::from_utf8_lossy(&da1);
        assert!(
            da1_str.starts_with("\x1b[?") && da1_str.ends_with('c'),
            "DA1 (CSI c) must return \\x1b[?...c via output_read(), got {:?}",
            da1_str
        );
    }

    fn run_keyboard_modifiers_and_modes<B: TestBackend>() {
        let mut b = B::new(24, 80).unwrap();

        // Ctrl+a -> 0x01
        b.keyboard_unichar('a', Modifiers::CTRL);
        assert_eq!(read_all_output(&mut b), b"\x01");

        // Ctrl+Space -> 0x00
        b.keyboard_unichar(' ', Modifiers::CTRL);
        assert_eq!(read_all_output(&mut b), b"\x00");

        // Alt+a -> ESC a
        b.keyboard_unichar('a', Modifiers::ALT);
        assert_eq!(read_all_output(&mut b), b"\x1ba");

        // Normal Up -> ESC [ A
        b.keyboard_key(TermKey::Up, Modifiers::empty());
        assert_eq!(read_all_output(&mut b), b"\x1b[A");

        // Ctrl+Up -> ESC [ 1 ; 5 A
        b.keyboard_key(TermKey::Up, Modifiers::CTRL);
        assert_eq!(read_all_output(&mut b), b"\x1b[1;5A");

        // Alt+Up -> ESC [ 1 ; 3 A
        b.keyboard_key(TermKey::Up, Modifiers::ALT);
        assert_eq!(read_all_output(&mut b), b"\x1b[1;3A");

        // Shift+Up -> ESC [ 1 ; 2 A
        b.keyboard_key(TermKey::Up, Modifiers::SHIFT);
        assert_eq!(read_all_output(&mut b), b"\x1b[1;2A");

        // DECCKM on -> Up becomes ESC O A
        b.process_input(b"\x1b[?1h").unwrap();
        let _ = read_all_output(&mut b);
        b.keyboard_key(TermKey::Up, Modifiers::empty());
        assert_eq!(read_all_output(&mut b), b"\x1bOA");

        // Bracketed paste OFF -> start/end paste emits nothing
        b.keyboard_start_paste();
        b.keyboard_end_paste();
        assert_eq!(read_all_output(&mut b), b"");

        // Bracketed paste ON -> emits ESC[200~ and ESC[201~
        b.process_input(b"\x1b[?2004h").unwrap();
        let _ = read_all_output(&mut b);
        b.keyboard_start_paste();
        assert_eq!(read_all_output(&mut b), b"\x1b[200~");
        b.keyboard_end_paste();
        assert_eq!(read_all_output(&mut b), b"\x1b[201~");
    }

    fn run_title_and_damage_accumulation<B: TestBackend>() {
        let mut b = B::new(24, 80).unwrap();
        assert_eq!(b.get_title(), None);

        b.process_input(b"\x1b]2;VtermRS Test\x07").unwrap();
        assert_eq!(b.get_title().as_deref(), Some("VtermRS Test"));

        b.clear_damage();
        b.process_input(b"\x1b[1;1HRow0").unwrap();
        b.process_input(b"\x1b[6;1HRow5").unwrap();
        let dmg = b.get_damage();
        assert_eq!(dmg.start_row, 0, "accumulated damage must still include row 0");
        assert!(dmg.end_row >= 6, "accumulated damage must include row 5, got {:?}", dmg);
    }

    macro_rules! conformance_suite {
        ($mod_name:ident, $backend_ty:ty) => {
            mod $mod_name {
                use super::*;

                #[test]
                fn basic_text_and_cursor() {
                    run_basic_text_and_cursor::<$backend_ty>();
                }
                #[test]
                fn colors_and_attributes() {
                    run_colors_and_attributes::<$backend_ty>();
                }
                #[test]
                fn wide_chars_and_continuation() {
                    run_wide_chars_and_continuation::<$backend_ty>();
                }
                #[test]
                fn scrollback_order_and_incremental() {
                    run_scrollback_order_and_incremental::<$backend_ty>();
                }
                #[test]
                fn scrollback_past_history_cap() {
                    run_scrollback_past_history_cap::<$backend_ty>();
                }
                #[test]
                fn alt_screen_toggle_and_no_duplication() {
                    run_alt_screen_toggle_and_no_duplication::<$backend_ty>();
                }
                #[test]
                fn resize_damage_and_scrollback_sync() {
                    run_resize_damage_and_scrollback_sync::<$backend_ty>();
                }
                #[test]
                fn oob_bounds_safety() {
                    run_oob_bounds_safety::<$backend_ty>();
                }
                #[test]
                fn terminal_query_responses() {
                    run_terminal_query_responses::<$backend_ty>();
                }
                #[test]
                fn keyboard_modifiers_and_modes() {
                    run_keyboard_modifiers_and_modes::<$backend_ty>();
                }
                #[test]
                fn title_and_damage_accumulation() {
                    run_title_and_damage_accumulation::<$backend_ty>();
                }
            }
        };
    }

    #[cfg(feature = "backend-libvtermrs")]
    conformance_suite!(libvtermrs, crate::backend::libvtermrs::LibvtermrsBackend);

    #[cfg(feature = "backend-wezterm")]
    conformance_suite!(wezterm, crate::backend::wezterm::WeztermBackend);

    #[cfg(feature = "backend-ghostty")]
    conformance_suite!(ghostty, crate::backend::ghostty::GhosttyBackend);

    #[cfg(feature = "backend-alacritty")]
    conformance_suite!(alacritty, crate::backend::alacritty::AlacrittyBackend);

    /// Reading rows after every chunk uses the dirty-row cache; a first read at
    /// the end rebuilds everything.  Both must show the same screen.
    #[cfg(feature = "backend-ghostty")]
    #[test]
    fn ghostty_incremental_rows_match_full_read() {
        use crate::backend::ghostty::GhosttyBackend;
        const PIECES: [&str; 18] = [
            "hello", "\r\n", "\u{d55c}\u{ae00}", "\x1b[31mred\x1b[0m", "\x1b[H", "\x1b[2J", "\x1b[3;5H", "\x1b[K",
            "\x1b[2;4r", "\x1b[r", "\x1b[L", "\x1b[M", "\x1bM", "\n\n\n", "\x1b[?1049h", "\x1b[?1049l", "\x1b[2S",
            "\x1b[4;30Hwrapping text",
        ];
        for seed in 0..200u64 {
            let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
            let mut incremental = GhosttyBackend::new(6, 40).unwrap();
            let mut fresh = GhosttyBackend::new(6, 40).unwrap();
            let mut log = Vec::new();
            for _ in 0..30 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let piece = PIECES[(state % PIECES.len() as u64) as usize];
                log.push(piece);
                incremental.process_input(piece.as_bytes()).unwrap();
                fresh.process_input(piece.as_bytes()).unwrap();
                let _ = incremental.get_screen_rows_batch(0, 6);
            }
            let a = incremental.get_screen_rows_batch(0, 6);
            let b = fresh.get_screen_rows_batch(0, 6);
            assert_eq!(format!("{a:?}"), format!("{b:?}"), "seed {seed}: {log:?}");
        }
    }
}
