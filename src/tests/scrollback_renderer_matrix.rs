//! Round 2 Matrix Tests: RingScrollback hot/cold zstd boundaries + OscInterceptor
//! deep malformed/chunked/multi-mode edge cases.

use crate::backend::{Cell, CellAttrs, Color, UnderlineStyle};
use crate::event::{create_event_channel, ColorTarget, TermEvent};
use crate::osc_interceptor::OscInterceptor;
use crate::scrollback::{RingScrollback, ScrollbackLine};

fn make_styled_line(tag: usize) -> ScrollbackLine {
    let text = format!("한글-LINE-{:05}-🔒", tag);
    let mut cells = Vec::new();
    for ch in text.chars() {
        let mut c = Cell::new(ch);
        c.width = if ch as u32 > 0x2000 { 2 } else { 1 };
        c.fg = Color::Rgb((tag % 256) as u8, 128, 64);
        c.bg = Color::Indexed((tag % 256) as u8);
        c.attrs = CellAttrs::BOLD | CellAttrs::CONCEAL;
        c.underline_style = UnderlineStyle::Curly;
        c.underline_color = Some(Color::Rgb(255, 0, 128));
        cells.push(c);
    }
    ScrollbackLine {
        cells,
        wrapped: false,
    }
}

#[test]
fn matrix_scrollback_capacity_zero_one_and_hot_cold_zstd_boundaries() {
    // 1. Capacity 0 must never store lines or panic on pop/get
    let mut sb0 = RingScrollback::new(0);
    sb0.push(make_styled_line(0));
    assert_eq!(sb0.len(), 0);
    assert!(sb0.pop().is_none());
    assert!(sb0.get_line(0).is_none());

    // 2. Capacity 1 evicts cleanly on second push
    let mut sb1 = RingScrollback::new(1);
    sb1.push(make_styled_line(1));
    sb1.push(make_styled_line(2));
    assert_eq!(sb1.len(), 1);
    let line = sb1.get_line(0).expect("line 0 must exist");
    let s: String = line.cells.iter().map(|c| c.chars[0]).collect();
    assert!(s.contains("00002"), "expected latest line 2, got {}", s);

    // 3. Spill across HOT_TIER_LINES (1024) into zstd cold tier + eviction
    let mut sb = RingScrollback::new(2200);
    for i in 0..2500 {
        sb.push(make_styled_line(i));
    }
    assert_eq!(sb.len(), 2200);
    assert!(sb.cold_block_count() > 0, "expected cold zstd blocks");
    // Out-of-bounds indices must return None safely
    assert!(sb.get_line(2200).is_none());
    assert!(sb.get_line(usize::MAX).is_none());

    // Verify oldest surviving line (index len-1 -> tag 300, since index 0 is newest)
    // survived zstd compression with full UTF-8, RGB, Indexed, CONCEAL, Curly underline,
    // and underline_color!
    let oldest = sb.get_line(sb.len() - 1).expect("oldest cold line");
    let oldest_str: String = oldest.cells.iter().map(|c| c.chars[0]).collect();
    assert!(
        oldest_str.contains("한글-LINE-00300-🔒"),
        "cold line corrupted: {}",
        oldest_str
    );
    assert!(oldest.cells[0].attrs.contains(CellAttrs::CONCEAL));
    assert_eq!(oldest.cells[0].underline_style, UnderlineStyle::Curly);
    assert_eq!(
        oldest.cells[0].underline_color,
        Some(Color::Rgb(255, 0, 128))
    );

    // Pop across hot->cold boundary (> 1024 pops) and verify exact reverse order
    for expected_tag in (1400..2500).rev() {
        let popped = sb.pop().expect("popped line");
        let s: String = popped.cells.iter().map(|c| c.chars[0]).collect();
        let needle = format!("{:05}", expected_tag);
        assert!(s.contains(&needle), "expected {}, got {}", needle, s);
    }
    assert_eq!(sb.len(), 1100);

    // Clear resets both hot and cold tiers cleanly
    sb.clear();
    assert_eq!(sb.len(), 0);
    assert!(sb.get_line(0).is_none());
    assert!(sb.pop().is_none());
}

#[test]
fn matrix_osc_round2_split_st_osc104_progress_iterm2_and_multi_decset() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // 1. Split ST terminator across chunks (`\x1b` at end of chunk 1, `\\` at start of chunk 2)
    let mut out = ic.process(b"\x1b]2;\xed\x95\x9c\xea\xb8\x80-TITLE\x1b");
    out.extend_from_slice(&ic.process(b"\\AFTER_ST"));
    assert_eq!(out, b"AFTER_ST");
    let events = ch.drain();
    assert!(events
        .iter()
        .any(|e| matches!(e, TermEvent::WindowTitleChanged(t) if t == "한글-TITLE")));

    // 2. OSC 104: reset specific indices + out-of-range/non-numeric + reset all (empty)
    let out = ic.process(b"\x1b]104;1;256;abc;2\x07\x1b]104\x07P");
    assert_eq!(out, b"P");
    let events = ch.drain();
    assert!(events.iter().any(|e| matches!(
        e,
        TermEvent::ColorChanged {
            target: ColorTarget::Palette(1),
            color: None
        }
    )));
    assert!(events.iter().any(|e| matches!(
        e,
        TermEvent::ColorChanged {
            target: ColorTarget::Palette(2),
            color: None
        }
    )));

    // 3. OSC 9;4 progress bar: valid, >100% clamp, malformed state/pct
    let out = ic.process(b"\x1b]9;4;1;50\x07\x1b]9;4;1;999\x07\x1b]9;4;99;abc\x07\x1b]9;4;0\x07Q");
    assert!(out.ends_with(b"Q"));

    // 4. OSC 1337 iTerm2 malformed File / SetUserVar must not panic or stall
    let out = ic.process(
        b"\x1b]1337;File=inline=1;size=0:!!!\x07\x1b]1337;File=no_colon\x07\x1b]1337;SetUserVar=K=!!!\x07\x1b]1337;SetUserVar=NOEQ\x07R",
    );
    assert!(out.ends_with(b"R"));

    // 5. Kitty Graphics with corrupted zlib (o=z) must NOT panic or hang
    let out = ic.process(b"\x1b_Ga=t,f=100,o=z;AAAA\x1b\\S");
    assert_eq!(out, b"S");

    // 6. Combined multi-mode DECSET in a single CSI (`CSI ? 1004 ; 2004 ; 2026 h`) + RIS reset
    let _ = ic.process(b"\x1b[?1004;2004;2026h");
    assert!(ic.is_sync_output_active());
    let _ = ic.process(b"\x1bc");
    assert!(!ic.is_sync_output_active());
}

#[test]
fn matrix_image_storage_limits_and_oversized_rejection() {
    use crate::image_storage::{ImageFormat, ImageLimits, ImageSource, ImageStorage};

    let limits = ImageLimits {
        max_image_size: 100,
        total_storage_limit: 150,
        max_pixels: 100,
        inline_threshold: 1024,
        temp_dir: None,
    };
    let mut storage = ImageStorage::new(limits);

    // 1. Valid 60-byte image stored
    let id1 = storage
        .store(ImageSource::Inline(vec![1u8; 60]), Some(10), Some(10), ImageFormat::Png)
        .expect("valid 60B image");
    assert_eq!(storage.count(), 1);
    assert_eq!(storage.total_size(), 60);

    // 2. Oversized image (> max_image_size) MUST be rejected WITHOUT evicting id1!
    let rejected = storage.store(
        ImageSource::Inline(vec![2u8; 120]),
        Some(10),
        Some(10),
        ImageFormat::Png,
    );
    assert!(rejected.is_none());
    assert!(storage.get(id1).is_some(), "existing valid image must survive rejected store");
    assert_eq!(storage.total_size(), 60);

    // 3. Pixel limit exceeded (> 100 pixels) rejected
    assert!(storage
        .store(ImageSource::Inline(vec![3u8; 10]), Some(20), Some(20), ImageFormat::Png)
        .is_none());

    // 4. FIFO eviction when adding valid images past total_storage_limit (150)
    let id2 = storage
        .store(ImageSource::Inline(vec![4u8; 80]), Some(5), Some(5), ImageFormat::Png)
        .expect("id2");
    assert_eq!(storage.count(), 2);
    let id3 = storage
        .store(ImageSource::Inline(vec![5u8; 80]), Some(5), Some(5), ImageFormat::Png)
        .expect("id3");
    assert!(storage.get(id1).is_none(), "oldest id1 should be evicted");
    assert!(storage.get(id2).is_some() || storage.get(id3).is_some());
    assert!(storage.total_size() <= 150);

    storage.clear();
    assert_eq!(storage.count(), 0);
    assert_eq!(storage.total_size(), 0);
}

#[test]
fn matrix_sixel_overflow_palette_autoselect_and_dcs_can_sub_abort() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // 1. Sixel color definition with huge RGB (> u32::MAX / 255) must not overflow/panic
    let huge_sixel = b"\x1bPq#0;2;999999999;999999999;999999999~\x1b\\";
    let _ = ic.process(huge_sixel);
    let _ = ch.drain();

    // 2. Sixel `#1;2;100;0;0~` defines color 1 (pure red) AND must select color 1 per DEC spec
    let red_sixel = b"\x1bPq\"1;1;2;6#1;2;100;0;0~\x1b\\";
    let _ = ic.process(red_sixel);
    let events = ch.drain();
    let img = events
        .iter()
        .find_map(|e| match e {
            TermEvent::SixelImage(img) => Some(img.clone()),
            _ => None,
        })
        .expect("valid sixel should emit SixelImage event");
    assert!(img.data.len() >= 3);
    assert_eq!(
        &img.data[0..3],
        &[255, 0, 0],
        "#1;2;100;0;0 must auto-select color 1 so pixel is red (255,0,0)"
    );

    // 3. DCS entry/param aborted by CAN (0x18) and SUB (0x1A) must return to Ground cleanly
    let out1 = ic.process(b"\x1bP\x18AFTER_CAN");
    assert_eq!(out1, b"AFTER_CAN", "CAN in DCS entry must abort back to Ground");

    let out2 = ic.process(b"\x1bP0;1\x1aAFTER_SUB");
    assert_eq!(out2, b"AFTER_SUB", "SUB in DCS param must abort back to Ground");
}

#[test]
fn matrix_terminal_state_extreme_row_indices_and_cold_scrollback() {
    use crate::backend::VtBackend;
    use crate::terminal_state::TerminalState;

    #[cfg(feature = "backend-libvtermrs")]
    let backend: Box<dyn crate::backend::VtBackend> =
        Box::new(crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).expect("backend"));
    #[cfg(all(not(feature = "backend-libvtermrs"), feature = "backend-wezterm"))]
    let backend: Box<dyn crate::backend::VtBackend> =
        Box::new(crate::backend::wezterm::WeztermBackend::new(4, 20).expect("backend"));

    let mut state = TerminalState::new(backend, 2500);
    state.process_input(b"HELLO").expect("input");

    // 1. i32::MIN must never panic with integer overflow
    assert_eq!(state.get_cell(i32::MIN, 0).char(), ' ');
    assert_eq!(state.get_line(i32::MIN).len(), 20);
    assert!(state.is_eol(i32::MIN, 0));

    // 2. row == 65536 (u16::MAX + 1) must NOT wrap to row 0 and return 'H'
    assert_eq!(
        state.get_cell(65536, 0).char(),
        ' ',
        "row 65536 must not truncate to u16 0"
    );
    assert_eq!(state.get_line(65536)[0].char(), ' ');
    assert!(state.is_eol(65536, 0));

    // 3. Cold zstd scrollback tier (> 2000 lines) must be readable via get_cell & get_line
    for i in 0..2050usize {
        state.push_scrollback_line(make_styled_line(i));
    }
    // Oldest line (index 2049, tag 0 -> starts with '한') is in the cold zstd tier
    let oldest_row = -(2050i32);
    let cell = state.get_cell(oldest_row, 0);
    assert_eq!(
        cell.char(),
        '한',
        "TerminalState::get_cell must read cold zstd scrollback tier"
    );
    let line = state.get_line(oldest_row);
    assert_eq!(
        line[0].char(),
        '한',
        "TerminalState::get_line must read cold zstd scrollback tier"
    );
}

#[test]
fn matrix_renderer_span_swap_hash_collision_and_resize_alt_screen_invalidation() {
    use crate::backend::{Cell, CellAttrs, Color, DamageRegion, UnderlineStyle, VtBackend};
    use crate::renderer::BatchRenderer;

    let make_cell = |ch: char, fg: &Color| Cell {
        chars: [ch, '\0', '\0', '\0', '\0', '\0'],
        char_count: 1,
        width: 1,
        fg: fg.clone(),
        bg: Color::Default,
        attrs: CellAttrs::empty(),
        underline_style: UnderlineStyle::None,
        underline_color: None,
    };

    // 1. Swapping face colors between two spans on identical text MUST NOT collide in RowHash
    let red = Color::Rgb(255, 0, 0);
    let blue = Color::Rgb(0, 0, 255);
    let row_a = vec![
        make_cell('A', &red),
        make_cell('B', &red),
        make_cell('C', &blue),
        make_cell('D', &blue),
    ];
    let row_b = vec![
        make_cell('A', &blue),
        make_cell('B', &blue),
        make_cell('C', &red),
        make_cell('D', &red),
    ];
    let hash_a = BatchRenderer::render_cells_to_hash_static(&row_a);
    let hash_b = BatchRenderer::render_cells_to_hash_static(&row_b);
    assert_ne!(
        hash_a.hash, hash_b.hash,
        "Swapped span styles must produce distinct RowHash values (no XOR cancellation)"
    );

    // 2. NUL cell (char_count == 1, chars[0] == '\0') must emit space so columns stay aligned
    let nul_row = vec![make_cell('\0', &Color::Default), make_cell('X', &red)];
    let nul_hash = BatchRenderer::render_cells_to_hash_static(&nul_row);
    assert_eq!(
        nul_hash.content, " X",
        "NUL cell must preserve column width as space"
    );

    // 3. prerender_diff must detect swapped spans AND must re-emit rows after handle_resize/set_alt_screen
    #[cfg(feature = "backend-libvtermrs")]
    let mut backend = crate::backend::libvtermrs::LibvtermrsBackend::new(4, 20).expect("backend");
    #[cfg(all(not(feature = "backend-libvtermrs"), feature = "backend-wezterm"))]
    let mut backend = crate::backend::wezterm::WeztermBackend::new(4, 20).expect("backend");

    let mut renderer = BatchRenderer::new();
    backend
        .process_input(b"\x1b[31mAB\x1b[34mCD\x1b[0m")
        .expect("input a");
    let dmg = DamageRegion {
        start_row: 0,
        end_row: 4,
        is_full_redraw: true,
    };
    let diff1 = renderer.prerender_diff(&backend, &dmg);
    assert!(!diff1.is_empty());

    // Swap colors on row 0 without changing text "ABCD"
    backend
        .process_input(b"\r\x1b[34mAB\x1b[31mCD\x1b[0m")
        .expect("input b");
    let diff2 = renderer.prerender_diff(&backend, &dmg);
    assert!(
        diff2.iter().any(|(r, _)| *r == 0),
        "prerender_diff must detect swapped span styles on row 0"
    );

    // Transition alt-screen -> prev_rows must be invalidated so identical row content is re-emitted
    renderer.set_alt_screen(true, 4);
    let diff3 = renderer.prerender_diff(&backend, &dmg);
    assert!(
        diff3.iter().any(|(r, _)| *r == 0),
        "set_alt_screen transition must invalidate prev_rows cache"
    );
}

#[test]
fn matrix_scrollback_decode_corrupt_oom_and_char_count_guard() {
    use crate::scrollback::decode_lines;

    // 1. Huge line_count (u32::MAX) on tiny 4-byte payload must return None, NOT OOM panic
    let oom_lines = [0xFFu8, 0xFF, 0xFF, 0xFF];
    assert!(decode_lines(&oom_lines).is_none());

    // 2. Valid 1 line header with huge cell_count (u32::MAX) must return None, NOT OOM panic
    let oom_cells = [1, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF];
    assert!(decode_lines(&oom_cells).is_none());

    // 3. Invalid char_count > 6 must be rejected with None rather than desyncing stream
    let mut bad_char_count = Vec::new();
    bad_char_count.extend_from_slice(&1u32.to_le_bytes()); // 1 line
    bad_char_count.push(0); // wrapped = false
    bad_char_count.extend_from_slice(&1u32.to_le_bytes()); // 1 cell
    bad_char_count.push(99); // invalid char_count > 6
    bad_char_count.extend_from_slice(&[0u8; 64]); // padding
    assert!(decode_lines(&bad_char_count).is_none());
}

#[test]
fn matrix_sixel_hls_color_model_and_autoselect() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // 1. Huge HLS params must not overflow/panic
    let _ = ic.process(b"\x1bPq\"1;1;2;6#2;1;999999999;999999999;999999999~\x1b\\");
    let _ = ch.drain();

    // 2. DEC Sixel HLS: H=120 (Red in DEC HLS), L=50%, S=100% -> pure red (255, 0, 0)
    let _ = ic.process(b"\x1bPq\"1;1;2;6#2;1;120;50;100~\x1b\\");
    let events = ch.drain();
    let img = events
        .iter()
        .find_map(|e| match e {
            TermEvent::SixelImage(img) => Some(img.clone()),
            _ => None,
        })
        .expect("HLS sixel should emit SixelImage event");
    assert!(img.data.len() >= 3);
    assert_eq!(
        &img.data[0..3],
        &[255, 0, 0],
        "DEC Sixel HLS #2;1;120;50;100 must decode to pure red and auto-select color 2"
    );
}

#[test]
fn matrix_renderer_newline_cr_sanitization_and_multiline_invariance() {
    use crate::backend::{Cell, CellAttrs, Color, UnderlineStyle};
    use crate::renderer::BatchRenderer;

    // 1. Single-char cell with '\n' or '\r' must be sanitized to space (never split a row into 2 buffer lines)
    let row = vec![
        Cell::new('A'),
        Cell::new('\n'),
        Cell::new('\r'),
        Cell::new('B'),
    ];
    let hash = BatchRenderer::render_cells_to_hash_static(&row);
    assert!(
        !hash.content.contains('\n') && !hash.content.contains('\r'),
        "RowHash.content must never contain raw newline or CR: {:?}",
        hash.content
    );
    assert_eq!(hash.content, "A  B");

    // 2. Multi-char cell containing embedded '\n' or '\r' must also strip/sanitize them
    let multi = Cell {
        chars: ['e', '\u{0301}', '\n', '\r', '\0', '\0'],
        char_count: 4,
        width: 1,
        fg: Color::Default,
        bg: Color::Default,
        attrs: CellAttrs::empty(),
        underline_style: UnderlineStyle::None,
        underline_color: None,
    };
    let multi_hash = BatchRenderer::render_cells_to_hash_static(&[multi, Cell::new('Z')]);
    assert!(
        !multi_hash.content.contains('\n') && !multi_hash.content.contains('\r'),
        "Multi-char cell must never emit raw newline or CR: {:?}",
        multi_hash.content
    );
    assert_eq!(multi_hash.content, "éZ");
}

#[test]
fn matrix_renderer_cell_char_count_oob_and_zero_width_jamo_no_hang() {
    use crate::backend::{Cell, CellAttrs, Color, UnderlineStyle};
    use crate::renderer::BatchRenderer;

    // 1. Corrupt char_count = 99 (> 6) must never panic in append_cell_chars / render_cells_to_hash_static
    let oob_cell = Cell {
        chars: ['A', '\n', '\r', 'B', '\0', '\0'],
        char_count: 99,
        width: 1,
        fg: Color::Default,
        bg: Color::Default,
        attrs: CellAttrs::empty(),
        underline_style: UnderlineStyle::None,
        underline_color: None,
    };
    // 2. Hangul Jamo cell with width == 0 must advance cleanly without hanging
    let jamo_zero_w = Cell {
        chars: ['\u{1100}', '\0', '\0', '\0', '\0', '\0'],
        char_count: 1,
        width: 0,
        fg: Color::Default,
        bg: Color::Default,
        attrs: CellAttrs::empty(),
        underline_style: UnderlineStyle::None,
        underline_color: None,
    };
    let hash = BatchRenderer::render_cells_to_hash_static(&[oob_cell, jamo_zero_w, Cell::new('Z')]);
    assert!(!hash.content.contains('\n') && !hash.content.contains('\r'));
    assert!(hash.content.starts_with("AB"));
    assert!(hash.content.ends_with('Z'));
}
