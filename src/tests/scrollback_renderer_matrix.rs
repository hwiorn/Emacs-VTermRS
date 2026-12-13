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
