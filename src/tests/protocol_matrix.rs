//! Comprehensive Protocol Spec, Malformed-Input, and Boundary Matrix Tests.
//!
//! Covers happy paths, spec corner cases, truncated/corrupted inputs, chunked
//! 1-byte delivery, integer overflows, and RIS/DECSTR mode resets.

use crate::event::{create_event_channel, ColorTarget, TermEvent};
use crate::osc_interceptor::{MouseButton, MouseEvent, MouseEventType, OscInterceptor};

fn feed_chunked(interceptor: &mut OscInterceptor, input: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for b in input {
        out.extend_from_slice(&interceptor.process(&[*b]));
    }
    out
}

#[test]
fn protocol_matrix_kitty_keyboard_full_spec_and_boundaries() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // 1. Push flags=3 (bits 1|2)
    ic.process(b"\x1b[>3u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 3);

    // 2. CSI = flags ; mode u updates current flags WITHOUT pushing onto stack
    // Mode 2 (OR bit 4) -> flags = 7, stack depth remains 1 (from step 1)
    ic.process(b"\x1b[=4;2u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 7);

    // Mode 3 (unset bit 1) -> flags = 6, stack depth still 1
    ic.process(b"\x1b[=1;3u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 6);

    // Mode 1 (replace with 2) -> flags = 2, stack depth still 1
    ic.process(b"\x1b[=2;1u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 2);

    // Pop 1 -> restores 0 from step 1's push (proving CSI = did NOT push!)
    ic.process(b"\x1b[<1u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 0);

    // 3. Unknown mode (99) does not panic or corrupt flags
    ic.process(b"\x1b[>5u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 5);
    ic.process(b"\x1b[=1;99u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 5);

    // 4. Default/zero pop count (CSI < u and CSI < 0 u) pops 1
    ic.process(b"\x1b[<0u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 0);

    // 5. 1-byte chunked delivery of push, query, pop
    let out = feed_chunked(&mut ic, b"\x1b[>3u\x1b[?u\x1b[<1uOK");
    assert_eq!(out, b"OK");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 0);

    // 6. DECSTR (CSI ! p) and RIS (ESC c) both reset flags & stack
    ic.process(b"\x1b[>7u");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 7);
    ic.process(b"\x1b[!p");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 0);

    ic.process(b"\x1b[>3u");
    ic.process(b"\x1bc");
    assert_eq!(ic.kitty_keyboard_flags().to_bits(), 0);

    let events = ch.drain();
    assert!(events
        .iter()
        .any(|e| matches!(e, TermEvent::KittyKeyboardQuery(_))));
}

#[test]
fn protocol_matrix_osc_4_10_11_12_chained_and_malformed() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // Multi-pair OSC 4 with BEL and ST, plus out-of-range & malformed entries
    let out = ic.process(b"\x1b]4;0;?;1;#112233;256;#ffffff;abc;#000000;2;badcolor;3;?\x07A");
    assert_eq!(out, b"A");
    let events = ch.drain();
    assert!(events
        .iter()
        .any(|e| matches!(e, TermEvent::ColorQuery(ColorTarget::Palette(0)))));
    assert!(events
        .iter()
        .any(|e| matches!(e, TermEvent::ColorChanged { target: ColorTarget::Palette(1), color: Some(_) })));
    assert!(events
        .iter()
        .any(|e| matches!(e, TermEvent::ColorQuery(ColorTarget::Palette(3)))));
    // Out-of-range 256 and badcolor must NOT emit invalid events
    assert!(!events
        .iter()
        .any(|e| matches!(e, TermEvent::ColorChanged { target: ColorTarget::Palette(2), .. })));

    // Chained OSC 10;?;?;? queries Foreground (10), Background (11), Cursor (12)
    let out = ic.process(b"\x1b]10;?;?;?\x07B");
    assert_eq!(out, b"B");
    let events = ch.drain();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TermEvent::ColorQuery(ColorTarget::Foreground))),
        "OSC 10;?;?;? must emit Foreground query"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TermEvent::ColorQuery(ColorTarget::Background))),
        "OSC 10;?;?;? must emit Background query for 2nd param"
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, TermEvent::ColorQuery(ColorTarget::Cursor))),
        "OSC 10;?;?;? must emit Cursor query for 3rd param"
    );

    // Truncated OSC interrupted by CAN (0x18) recovers cleanly for subsequent plain text
    let out = ic.process(b"\x1b]4;1;#ff0000\x18RECOVERED");
    assert!(
        out.ends_with(b"RECOVERED"),
        "expected RECOVERED after CAN abort, got {:?}",
        String::from_utf8_lossy(&out)
    );

    // Odd trailing parameter in OSC 4 must not panic and must preserve trailing text
    let out = ic.process(b"\x1b]4;1\x07Z");
    assert!(out.ends_with(b"Z"));
}

#[test]
fn protocol_matrix_osc_52_malformed_and_edge_cases() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // Valid unpadded + whitespace base64 ("hi" = "aGk")
    ic.process(b"\x1b]52;c; aG\r\nk \x07");
    let events = ch.drain();
    assert!(events.iter().any(
        |e| matches!(e, TermEvent::ClipboardSet { data, .. } if data == "hi")
    ));

    // Invalid base64 must not panic or emit garbage
    let out = ic.process(b"\x1b]52;c;!!!not-base64!!!\x07PLAIN");
    assert_eq!(out, b"PLAIN");
    let events = ch.drain();
    assert!(!events
        .iter()
        .any(|e| matches!(e, TermEvent::ClipboardSet { .. })));

    // Empty payload clears clipboard
    ic.process(b"\x1b]52;c;\x07");
    let events = ch.drain();
    assert!(events.iter().any(
        |e| matches!(e, TermEvent::ClipboardSet { data, .. } if data.is_empty())
    ));

    // Query '?'
    ic.process(b"\x1b]52;c;?\x1b\\");
    let events = ch.drain();
    assert!(events
        .iter()
        .any(|e| matches!(e, TermEvent::ClipboardQuery(_))));

    // 1-byte chunked OSC 52
    let out = feed_chunked(&mut ic, b"\x1b]52;c;aGVsbG8=\x07END");
    assert_eq!(out, b"END");
    let events = ch.drain();
    assert!(events.iter().any(
        |e| matches!(e, TermEvent::ClipboardSet { data, .. } if data == "hello")
    ));
}

#[test]
fn protocol_matrix_osc_7_8_133_51_malformed_inputs() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // OSC 7 empty / malformed percent-encoding must not panic
    let out = ic.process(b"\x1b]7;\x07\x1b]7;file://host/tmp/%ZZ%2\x07A");
    assert_eq!(out, b"A");

    // OSC 8 missing second ';' and empty close
    let out = ic.process(b"\x1b]8;onlyone\x07\x1b]8;;https://example.com\x07link\x1b]8;;\x07B");
    assert!(out.contains(&b'B'));

    // OSC 133 missing/non-numeric exit code and unknown marker
    let out = ic.process(b"\x1b]133;A\x07\x1b]133;D\x07\x1b]133;D;notanumber\x07\x1b]133;Z\x07C");
    assert!(out.ends_with(b"C"));

    // OSC 51 empty, unclosed quote, valid escaped quote
    let out = ic.process(
        b"\x1b]51;E\x07\x1b]51;Efind-file \"unclosed\x07\x1b]51;Emessage \"hi \\\"there\\\"\"\x07D",
    );
    assert!(out.ends_with(b"D"));

    let events = ch.drain();
    assert!(events
        .iter()
        .any(|e| matches!(e, TermEvent::EmacsShellCommand { command, .. } if command == "message")));
}

#[test]
fn protocol_matrix_apc_sixel_and_csi_overflow_recovery() {
    let ch = create_event_channel();
    let mut ic = OscInterceptor::new();
    ic.set_event_sender(ch.sender());

    // Malformed Kitty graphics APC (bad kv, zero size, bad base64)
    let out = ic.process(b"\x1b_Ga=t,s=0,v=0,badkv;!!!\x1b\\OK1");
    assert_eq!(out, b"OK1");

    // Truncated chunked APC abandoned by RIS must not lock up parser
    let out = ic.process(b"\x1b_Ga=t,m=1;AAAA\x1b\\\x1bcOK2");
    assert!(out.ends_with(b"OK2"));

    // Malformed / empty Sixel
    let out = ic.process(b"\x1bPqinvalid-sixel-bytes\x1b\\OK3");
    assert!(out.ends_with(b"OK3"));

    // CSI integer overflow & huge param count must not panic or hang
    let mut huge_csi = b"\x1b[?99999999999999999999999h\x1b[".to_vec();
    for _ in 0..200 {
        huge_csi.extend_from_slice(b"1;");
    }
    huge_csi.extend_from_slice(b"0mAFTER");
    let out = ic.process(&huge_csi);
    assert!(out.ends_with(b"AFTER"));
}

#[test]
fn protocol_matrix_mouse_encoding_boundary_coordinates() {
    let mut ic = OscInterceptor::new();
    // Enable SGR + 1003
    ic.process(b"\x1b[?1003h\x1b[?1006h");
    assert!(ic.mouse_mode().any_event);
    assert!(ic.mouse_mode().sgr);

    // Extreme boundary coordinates must never panic or overflow
    for &(col, row) in &[(0u16, 0u16), (1, 1), (222, 222), (500, 500), (u16::MAX, u16::MAX)] {
        let ev = MouseEvent {
            button: MouseButton::Left,
            event_type: MouseEventType::Press,
            col,
            row,
            shift: false,
            meta: false,
            ctrl: false,
        };
        let sgr = ic.encode_mouse_event(&ev);
        assert!(!sgr.is_empty());
    }

    // X10 mode boundary (clamps/drops out-of-range cleanly without u8 overflow)
    ic.process(b"\x1b[?1006l");
    for &(col, row) in &[(0u16, 0u16), (222, 222), (500, 500), (u16::MAX, u16::MAX)] {
        let ev = MouseEvent {
            button: MouseButton::Left,
            event_type: MouseEventType::Press,
            col,
            row,
            shift: false,
            meta: false,
            ctrl: false,
        };
        let _ = ic.encode_mouse_event(&ev);
    }

    // RIS resets mouse mode
    ic.process(b"\x1bc");
    assert!(!ic.mouse_mode().any_event);
    assert!(!ic.mouse_mode().sgr);
}
