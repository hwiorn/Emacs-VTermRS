use std::time::Instant;

#[path = "../src/backend/mod.rs"]
mod backend;

#[path = "../src/scrollback.rs"]
mod scrollback;

#[path = "../src/image_storage.rs"]
mod image_storage;

#[path = "../src/color_names.rs"]
mod color_names;

#[path = "../src/osc_interceptor.rs"]
mod osc_interceptor;

#[path = "../src/event.rs"]
mod event;

#[path = "../src/renderer.rs"]
mod renderer;

use backend::VtBackend;
use osc_interceptor::OscInterceptor;
use renderer::BatchRenderer;

const ROWS: u16 = 24;
const COLS: u16 = 80;
const ITERATIONS: u32 = 1000;

fn bench_process_input<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    let test_data = b"Hello, World!\r\n\x1b[32mGreen text\x1b[0m\r\n";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        backend.process_input(test_data).unwrap();
    }
    let elapsed = start.elapsed();

    println!(
        "{}: process_input {} iterations in {:?} ({:.2} ops/sec)",
        name,
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_get_cell<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    backend
        .process_input(b"Hello, World!\r\n\x1b[32mGreen text\x1b[0m\r\n")
        .unwrap();

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        for row in 0..ROWS as i32 {
            for col in 0..COLS {
                let _ = backend.get_cell(row, col);
            }
        }
    }
    let elapsed = start.elapsed();
    let total_cells = ITERATIONS as u64 * ROWS as u64 * COLS as u64;

    println!(
        "{}: get_cell {} cells in {:?} ({:.2} cells/sec)",
        name,
        total_cells,
        elapsed,
        total_cells as f64 / elapsed.as_secs_f64()
    );
}

fn bench_large_output<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    let mut large_data = Vec::with_capacity(10000);
    for i in 0..100 {
        large_data.extend_from_slice(format!("Line {}: ", i).as_bytes());
        large_data
            .extend_from_slice(b"Lorem ipsum dolor sit amet, consectetur adipiscing elit.\r\n");
    }

    let start = Instant::now();
    for _ in 0..100 {
        backend.process_input(&large_data).unwrap();
    }
    let elapsed = start.elapsed();
    let total_bytes = large_data.len() * 100;

    println!(
        "{}: large_output {} bytes in {:?} ({:.2} MB/sec)",
        name,
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_get_rows_batch<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    backend
        .process_input(b"Hello, World!\r\n\x1b[32mGreen text\x1b[0m\r\n")
        .unwrap();

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = backend.get_rows_batch(0, ROWS as i32);
    }
    let elapsed = start.elapsed();

    println!(
        "{}: get_rows_batch {} iterations in {:?} ({:.2} ops/sec)",
        name,
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_resize<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    backend.process_input(b"Some initial content\r\n").unwrap();

    let start = Instant::now();
    for i in 0..ITERATIONS {
        let new_rows = 20 + (i % 20) as u16;
        let new_cols = 60 + (i % 40) as u16;
        backend.resize(new_rows, new_cols).unwrap();
    }
    let elapsed = start.elapsed();

    println!(
        "{}: resize {} iterations in {:?} ({:.2} ops/sec)",
        name,
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_korean_output<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    // Korean text with spaces (the pattern that caused the bug)
    let korean_data =
        "무제 폴더\r\nLG하이텔레v1_prompt.xlsx\r\n한글 테스트 파일.txt\r\n".as_bytes();

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        backend.process_input(korean_data).unwrap();
    }
    let elapsed = start.elapsed();
    let total_bytes = korean_data.len() as u64 * ITERATIONS as u64;

    println!(
        "{}: korean_output {} bytes in {:?} ({:.2} MB/sec)",
        name,
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_korean_cell_extraction<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    // Fill screen with Korean text
    let korean_line = "가나다라마바사아자차카타파하 테스트\r\n";
    for _ in 0..ROWS {
        backend.process_input(korean_line.as_bytes()).unwrap();
    }

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let rows = backend.get_screen_rows_batch(0, ROWS);
        for row in &rows {
            let mut text = String::new();
            let mut prev_width = 0u8;
            for cell in row {
                if cell.width == 0 {
                    continue;
                }
                if prev_width > 1 && cell.char_count == 1 && cell.chars[0] == ' ' {
                    prev_width = cell.width;
                    continue;
                }
                for i in 0..cell.char_count as usize {
                    if cell.chars[i] != '\0' {
                        text.push(cell.chars[i]);
                    }
                }
                prev_width = cell.width;
            }
            std::hint::black_box(&text);
        }
    }
    let elapsed = start.elapsed();

    println!(
        "{}: korean_cell_extraction {} iterations in {:?} ({:.2} ops/sec)",
        name,
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_ls_style_output<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    // Simulates ls -lah output with Korean filenames
    let ls_output = concat!(
        "-rw-r--r--  1 user  staff  1.2K Jan 19 12:00 무제 폴더\r\n",
        "-rw-r--r--  1 user  staff   16K Mar 27  2025 LG하이텔레v1_prompt.xlsx\r\n",
        "-rw-r--r--  1 user  staff   12K Nov 26 10:42 LLMflow_입력변수_20251125.xlsx\r\n",
        "-rw-r--r--  1 user  staff  4.5K Dec 15 09:30 고도화 라피치 디파이 상세 분석.pptx\r\n",
        "drwxr-xr-x  5 user  staff   160 Jan 10 14:22 2차 고도화-변경개발-\r\n",
    );

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        backend.process_input(ls_output.as_bytes()).unwrap();
    }
    let elapsed = start.elapsed();
    let total_bytes = ls_output.len() as u64 * ITERATIONS as u64;

    println!(
        "{}: ls_style_output {} bytes in {:?} ({:.2} MB/sec)",
        name,
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn test_keyboard<B: VtBackend>(name: &str) {
    use backend::{Modifiers, TermKey};

    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    println!("{}: Keyboard encoding test", name);

    // Test backspace
    backend.keyboard_key(TermKey::Backspace, Modifiers::empty());
    let mut buf = [0u8; 64];
    let n = backend.output_read(&mut buf);
    println!(
        "  Backspace -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );

    // Test arrow up
    backend.keyboard_key(TermKey::Up, Modifiers::empty());
    let n = backend.output_read(&mut buf);
    println!(
        "  Up -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );

    // Test arrow down
    backend.keyboard_key(TermKey::Down, Modifiers::empty());
    let n = backend.output_read(&mut buf);
    println!(
        "  Down -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );

    // Test arrow left
    backend.keyboard_key(TermKey::Left, Modifiers::empty());
    let n = backend.output_read(&mut buf);
    println!(
        "  Left -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );

    // Test arrow right
    backend.keyboard_key(TermKey::Right, Modifiers::empty());
    let n = backend.output_read(&mut buf);
    println!(
        "  Right -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );

    // Test Enter (as unichar \r)
    backend.keyboard_unichar('\r', Modifiers::empty());
    let n = backend.output_read(&mut buf);
    println!(
        "  Enter (\\r) -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );

    // Test 'a'
    backend.keyboard_unichar('a', Modifiers::empty());
    let n = backend.output_read(&mut buf);
    println!(
        "  'a' -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );

    // Test Ctrl+C
    backend.keyboard_unichar('c', Modifiers::CTRL);
    let n = backend.output_read(&mut buf);
    println!(
        "  Ctrl+C -> {:?} (hex: {:02x?})",
        String::from_utf8_lossy(&buf[..n]),
        &buf[..n]
    );
}

fn compare_cells<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    backend
        .process_input(b"Hello\x1b[32mGreen\x1b[0m World\r\n")
        .unwrap();

    let rows = backend.get_rows_batch(0, 1);
    if let Some(row) = rows.first() {
        let mut style_changes = 0;
        let mut last_fg = backend::Color::Default;
        let mut last_bg = backend::Color::Default;

        for (i, cell) in row.iter().enumerate().take(20) {
            if cell.fg != last_fg || cell.bg != last_bg {
                style_changes += 1;
                last_fg = cell.fg.clone();
                last_bg = cell.bg.clone();
            }
            print!("{}: {:?}/{:?} ", i, cell.fg, cell.bg);
        }
        println!();
        println!(
            "{}: {} style changes in first 20 cells",
            name, style_changes
        );
    }
}

// =============================================================================
// OSC Interceptor Benchmarks
// =============================================================================

fn bench_interceptor_plain_text() {
    let mut interceptor = OscInterceptor::new();

    // Plain text without any escape sequences
    let plain_text = b"Hello, World! This is plain text without any escape sequences.\r\n";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(plain_text);
    }
    let elapsed = start.elapsed();
    let total_bytes = plain_text.len() as u64 * ITERATIONS as u64;

    println!(
        "interceptor: plain_text {} bytes in {:?} ({:.2} MB/sec)",
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_mixed_escapes() {
    let mut interceptor = OscInterceptor::new();

    // Mixed content: text + SGR (colors) + cursor movement
    let mixed_data = b"Hello \x1b[32mGreen\x1b[0m \x1b[1;31mBold Red\x1b[0m text\r\n\x1b[2J\x1b[H";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(mixed_data);
    }
    let elapsed = start.elapsed();
    let total_bytes = mixed_data.len() as u64 * ITERATIONS as u64;

    println!(
        "interceptor: mixed_escapes {} bytes in {:?} ({:.2} MB/sec)",
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_osc_sequences() {
    let mut interceptor = OscInterceptor::new();

    // OSC sequences that get intercepted
    let osc_data =
        b"\x1b]52;c;SGVsbG8gV29ybGQ=\x07\x1b]7;file:///home/user\x07\x1b]0;Window Title\x07";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(osc_data);
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: osc_sequences {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_mouse_mode() {
    let mut interceptor = OscInterceptor::new();

    // Mouse mode enable/disable sequences
    let mouse_data = b"\x1b[?1000h\x1b[?1006h\x1b[?1003h\x1b[?1003l\x1b[?1006l\x1b[?1000l";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(mouse_data);
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: mouse_mode {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_large_passthrough() {
    let mut interceptor = OscInterceptor::new();

    // Large data that passes through (simulating TUI app output)
    let mut large_data = Vec::with_capacity(100_000);
    for i in 0..1000 {
        large_data.extend_from_slice(format!("\x1b[{};1HLine {:04}: ", i % 24 + 1, i).as_bytes());
        large_data.extend_from_slice(b"Lorem ipsum dolor sit amet, consectetur adipiscing elit.");
        large_data.extend_from_slice(b"\x1b[K"); // Clear to end of line
    }

    let start = Instant::now();
    for _ in 0..100 {
        let _ = interceptor.process(&large_data);
    }
    let elapsed = start.elapsed();
    let total_bytes = large_data.len() * 100;

    println!(
        "interceptor: large_passthrough {} bytes in {:?} ({:.2} MB/sec)",
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_kitty_keyboard() {
    let mut interceptor = OscInterceptor::new();

    // Kitty keyboard protocol sequences
    let kitty_data = b"\x1b[>1u\x1b[?u\x1b[<u\x1b[>5u\x1b[<u";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(kitty_data);
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: kitty_keyboard {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_hyperlinks() {
    let mut interceptor = OscInterceptor::new();

    // OSC 8 hyperlinks
    let hyperlink_data =
        b"\x1b]8;id=link1;https://example.com\x07Click here\x1b]8;;\x07 for more info";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(hyperlink_data);
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: hyperlinks {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_iterm2_small_image() {
    use base64_simd::STANDARD as BASE64;
    let mut interceptor = OscInterceptor::new();

    // Small inline image (1KB PNG-like data)
    let fake_png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]; // PNG header
    let mut image_data = fake_png.clone();
    image_data.extend(vec![0u8; 1024 - 8]); // Pad to 1KB

    let name_b64 = BASE64.encode_to_string(b"test.png");
    let data_b64 = BASE64.encode_to_string(&image_data);
    let osc_1337 = format!(
        "\x1b]1337;File=name={};inline=1;width=100px;height=50:{}\x07",
        name_b64, data_b64
    );

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(osc_1337.as_bytes());
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: iterm2_small_image (1KB) {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_iterm2_medium_image() {
    use base64_simd::STANDARD as BASE64;
    let mut interceptor = OscInterceptor::new();

    // Medium inline image (64KB - at threshold)
    let image_data = vec![0u8; 64 * 1024];
    let name_b64 = BASE64.encode_to_string(b"medium.png");
    let data_b64 = BASE64.encode_to_string(&image_data);
    let osc_1337 = format!("\x1b]1337;File=name={};inline=1:{}\x07", name_b64, data_b64);

    let start = Instant::now();
    for _ in 0..100 {
        let _ = interceptor.process(osc_1337.as_bytes());
    }
    let elapsed = start.elapsed();
    let total_bytes = osc_1337.len() * 100;

    println!(
        "interceptor: iterm2_medium_image (64KB) {} bytes in {:?} ({:.2} MB/sec)",
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_iterm2_large_image() {
    use base64_simd::STANDARD as BASE64;
    let mut interceptor = OscInterceptor::new();

    // Large inline image (1MB - above threshold, triggers temp file)
    let image_data = vec![0u8; 1024 * 1024];
    let name_b64 = BASE64.encode_to_string(b"large.png");
    let data_b64 = BASE64.encode_to_string(&image_data);
    let osc_1337 = format!("\x1b]1337;File=name={};inline=1:{}\x07", name_b64, data_b64);

    let start = Instant::now();
    for _ in 0..10 {
        let _ = interceptor.process(osc_1337.as_bytes());
    }
    let elapsed = start.elapsed();
    let total_bytes = osc_1337.len() * 10;

    println!(
        "interceptor: iterm2_large_image (1MB) {} bytes in {:?} ({:.2} MB/sec)",
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_kitty_graphics_single() {
    use base64_simd::STANDARD as BASE64;
    let mut interceptor = OscInterceptor::new();

    // Kitty graphics protocol - single transmission
    let image_data = vec![0u8; 4096];
    let data_b64 = BASE64.encode_to_string(&image_data);
    let kitty_apc = format!("\x1b_Ga=T,f=100,s=64,v=64;{}\x1b\\", data_b64);

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(kitty_apc.as_bytes());
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: kitty_graphics_single (4KB) {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_kitty_graphics_chunked() {
    use base64_simd::STANDARD as BASE64;
    let mut interceptor = OscInterceptor::new();

    // Kitty graphics protocol - chunked transmission (simulating large image)
    let chunk_size = 4096;
    let num_chunks = 16; // 64KB total
    let chunk_data = vec![0u8; chunk_size];
    let chunk_b64 = BASE64.encode_to_string(&chunk_data);

    let mut chunks = Vec::new();
    for i in 0..num_chunks {
        let more = if i < num_chunks - 1 { 1 } else { 0 };
        chunks.push(format!("\x1b_Ga=t,i=1,m={};{}\x1b\\", more, chunk_b64));
    }

    let start = Instant::now();
    for _ in 0..100 {
        for chunk in &chunks {
            let _ = interceptor.process(chunk.as_bytes());
        }
    }
    let elapsed = start.elapsed();
    let total_bytes: usize = chunks.iter().map(|c| c.len()).sum::<usize>() * 100;

    println!(
        "interceptor: kitty_graphics_chunked (64KB in 16 chunks) {} bytes in {:?} ({:.2} MB/sec)",
        total_bytes,
        elapsed,
        (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_file_transfer() {
    use base64_simd::STANDARD as BASE64;
    let mut interceptor = OscInterceptor::new();

    // File transfer (download) - OSC 1337 with inline=0
    let file_data = vec![0u8; 10 * 1024]; // 10KB file
    let name_b64 = BASE64.encode_to_string(b"document.pdf");
    let data_b64 = BASE64.encode_to_string(&file_data);
    let osc_1337 = format!(
        "\x1b]1337;File=name={};inline=0;size=10240:{}\x07",
        name_b64, data_b64
    );

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(osc_1337.as_bytes());
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: file_transfer (10KB) {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_audio_data() {
    use base64_simd::STANDARD as BASE64;
    let mut interceptor = OscInterceptor::new();

    // Audio data - custom OSC 99
    let audio_data = vec![0u8; 8 * 1024]; // 8KB audio
    let name_b64 = BASE64.encode_to_string(b"alert.mp3");
    let data_b64 = BASE64.encode_to_string(&audio_data);
    let osc_99 = format!("\x1b]99;name={};type=audio/mpeg:{}\x07", name_b64, data_b64);

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(osc_99.as_bytes());
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: audio_data (8KB) {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_base64_decode_comparison() {
    use base64_simd::STANDARD as BASE64;

    // Compare base64 decode performance at different sizes
    let sizes = [1024, 4096, 16384, 65536, 262144, 1048576];

    println!("interceptor: base64_simd decode performance:");
    for size in sizes {
        let data = vec![0u8; size];
        let encoded = BASE64.encode_to_string(&data);

        let start = Instant::now();
        let iterations = if size > 100000 { 100 } else { 1000 };
        for _ in 0..iterations {
            let _ = BASE64.decode_to_vec(&encoded);
        }
        let elapsed = start.elapsed();
        let total_bytes = encoded.len() * iterations;

        println!(
            "  {:>7} bytes: {:.2} MB/sec",
            size,
            (total_bytes as f64 / 1_000_000.0) / elapsed.as_secs_f64()
        );
    }
}

fn bench_interceptor_hex_decode_lut() {
    const HEX_DECODE_LUT: [u8; 256] = {
        let mut lut = [255u8; 256];
        lut[b'0' as usize] = 0;
        lut[b'1' as usize] = 1;
        lut[b'2' as usize] = 2;
        lut[b'3' as usize] = 3;
        lut[b'4' as usize] = 4;
        lut[b'5' as usize] = 5;
        lut[b'6' as usize] = 6;
        lut[b'7' as usize] = 7;
        lut[b'8' as usize] = 8;
        lut[b'9' as usize] = 9;
        lut[b'a' as usize] = 10;
        lut[b'b' as usize] = 11;
        lut[b'c' as usize] = 12;
        lut[b'd' as usize] = 13;
        lut[b'e' as usize] = 14;
        lut[b'f' as usize] = 15;
        lut[b'A' as usize] = 10;
        lut[b'B' as usize] = 11;
        lut[b'C' as usize] = 12;
        lut[b'D' as usize] = 13;
        lut[b'E' as usize] = 14;
        lut[b'F' as usize] = 15;
        lut
    };

    #[inline]
    fn hex_to_u8_lut(bytes: &[u8]) -> Option<u8> {
        if bytes.len() < 2 {
            return None;
        }
        let hi = HEX_DECODE_LUT[bytes[0] as usize];
        let lo = HEX_DECODE_LUT[bytes[1] as usize];
        if hi == 255 || lo == 255 {
            return None;
        }
        Some((hi << 4) | lo)
    }

    println!("interceptor: hex decode LUT performance:");

    let test_cases: Vec<(&str, &[u8])> = vec![
        ("Color parsing (#RRGGBB)", b"#ff00aa"),
        ("RGB color (rgb:RR/GG/BB)", b"ff/00/aa"),
        ("URL encoding (%XX)", b"%20%3A%2F"),
    ];

    for (name, hex_data) in test_cases {
        let iterations = 1_000_000;
        let start = Instant::now();

        for _ in 0..iterations {
            for i in (0..hex_data.len()).step_by(2) {
                if hex_data[i] == b'#' || hex_data[i] == b'%' || hex_data[i] == b'/' {
                    continue;
                }
                let _ = hex_to_u8_lut(&hex_data[i..]);
            }
        }

        let elapsed = start.elapsed();
        println!(
            "  {}: {:.2}M ops/sec",
            name,
            (iterations as f64 / 1_000_000.0) / elapsed.as_secs_f64()
        );
    }
}

fn bench_interceptor_shell_integration() {
    let mut interceptor = OscInterceptor::new();

    // Shell integration sequences (FinalTerm/iTerm2 OSC 133)
    let shell_data = b"\x1b]133;A\x07command\x1b]133;B\x07\x1b]133;C\x07output\r\n\x1b]133;D;0\x07";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(shell_data);
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: shell_integration {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_notifications() {
    let mut interceptor = OscInterceptor::new();

    // Desktop notifications (OSC 9 and OSC 777)
    let notification_data =
        b"\x1b]9;Build completed successfully!\x07\x1b]777;notify;Build;Done!\x07";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(notification_data);
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: notifications {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_interceptor_color_queries() {
    let mut interceptor = OscInterceptor::new();

    // Color palette queries and sets (OSC 4, 10, 11, 12)
    let color_data = b"\x1b]4;1;rgb:ff/00/00\x07\x1b]10;rgb:f0/f0/f0\x07\x1b]11;rgb:20/20/20\x07\x1b]12;rgb:00/ff/00\x07";

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = interceptor.process(color_data);
    }
    let elapsed = start.elapsed();

    println!(
        "interceptor: color_queries {} iterations in {:?} ({:.2} ops/sec)",
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_renderer_prerender_frame<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");
    let renderer = BatchRenderer::new();

    for _ in 0..ROWS {
        backend
            .process_input(b"\x1b[32mGreen\x1b[0m \x1b[1;31mBold Red\x1b[0m normal text here\r\n")
            .unwrap();
    }

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = renderer.prerender_frame(&backend);
    }
    let elapsed = start.elapsed();

    println!(
        "{}: prerender_frame (24x80) {} iterations in {:?} ({:.2} ops/sec)",
        name,
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn bench_renderer_prerender_frame_large<B: VtBackend>(name: &str) {
    let large_rows: u16 = 100;
    let large_cols: u16 = 200;
    let mut backend = B::new(large_rows, large_cols).expect("Failed to create backend");
    let renderer = BatchRenderer::new();

    for _ in 0..large_rows {
        backend
            .process_input(b"\x1b[32mGreen\x1b[0m \x1b[1;31mBold Red\x1b[0m normal text here padding padding padding padding\r\n")
            .unwrap();
    }

    let iterations = 100;
    let start = Instant::now();
    for _ in 0..iterations {
        let _ = renderer.prerender_frame(&backend);
    }
    let elapsed = start.elapsed();

    println!(
        "{}: prerender_frame (100x200) {} iterations in {:?} ({:.2} ops/sec)",
        name,
        iterations,
        elapsed,
        iterations as f64 / elapsed.as_secs_f64()
    );
}

fn bench_renderer_render_cells_to_hash<B: VtBackend>(name: &str) {
    let mut backend = B::new(ROWS, COLS).expect("Failed to create backend");

    backend
        .process_input(b"\x1b[32mGreen\x1b[0m \x1b[1;31mBold Red\x1b[0m normal text here\r\n")
        .unwrap();

    let rows = backend.get_screen_rows_batch(0, 1);
    let row_cells = &rows[0];

    let start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ = BatchRenderer::render_cells_to_hash_static(row_cells);
    }
    let elapsed = start.elapsed();

    println!(
        "{}: render_cells_to_hash {} iterations in {:?} ({:.2} ops/sec)",
        name,
        ITERATIONS,
        elapsed,
        ITERATIONS as f64 / elapsed.as_secs_f64()
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let run_keyboard_test = args.iter().any(|a| a == "--keyboard" || a == "-k");
    let run_cell_compare = args.iter().any(|a| a == "--cells" || a == "-c");
    let run_interceptor = args.iter().any(|a| a == "--interceptor" || a == "-i");
    let run_server = args.iter().any(|a| a == "--server" || a == "-s");

    if run_server {
        bench_server_serialization();
        return;
    }

    if run_interceptor {
        println!("=== OSC Interceptor Benchmarks ===\n");

        println!("--- Basic Protocol Handling ---");
        bench_interceptor_plain_text();
        bench_interceptor_mixed_escapes();
        bench_interceptor_large_passthrough();
        println!();

        println!("--- OSC Sequences ---");
        bench_interceptor_osc_sequences();
        bench_interceptor_hyperlinks();
        bench_interceptor_shell_integration();
        bench_interceptor_notifications();
        bench_interceptor_color_queries();
        println!();

        println!("--- Keyboard/Mouse Protocols ---");
        bench_interceptor_mouse_mode();
        bench_interceptor_kitty_keyboard();
        println!();

        println!("--- Image Protocols (iTerm2 OSC 1337) ---");
        bench_interceptor_iterm2_small_image();
        bench_interceptor_iterm2_medium_image();
        bench_interceptor_iterm2_large_image();
        println!();

        println!("--- Image Protocols (Kitty Graphics) ---");
        bench_interceptor_kitty_graphics_single();
        bench_interceptor_kitty_graphics_chunked();
        println!();

        println!("--- File/Audio Transfer ---");
        bench_interceptor_file_transfer();
        bench_interceptor_audio_data();
        println!();

        println!("--- Base64 SIMD Performance ---");
        bench_interceptor_base64_decode_comparison();
        println!();

        println!("--- Hex Decode LUT Performance ---");
        bench_interceptor_hex_decode_lut();
        println!();

        return;
    }

    if run_cell_compare {
        println!("=== Cell Comparison Test ===\n");

        #[cfg(feature = "backend-libvterm")]
        {
            use backend::libvterm::LibvtermBackend;
            compare_cells::<LibvtermBackend>("libvterm(C)");
            println!();
        }

        #[cfg(feature = "backend-libvtermrs")]
        {
            use backend::libvtermrs::LibvtermrsBackend;
            compare_cells::<LibvtermrsBackend>("libvtermrs(Rust)");
            println!();
        }

        #[cfg(feature = "backend-ghostty")]
        {
            use backend::ghostty::GhosttyBackend;
            compare_cells::<GhosttyBackend>("ghostty");
            println!();
        }

        #[cfg(feature = "backend-wezterm")]
        {
            use backend::wezterm::WeztermBackend;
            compare_cells::<WeztermBackend>("wezterm");
            println!();
        }

        #[cfg(feature = "backend-alacritty")]
        {
            use backend::alacritty::AlacrittyBackend;
            compare_cells::<AlacrittyBackend>("alacritty");
            println!();
        }

        return;
    }

    if run_keyboard_test {
        println!("=== Keyboard Encoding Test ===\n");

        #[cfg(feature = "backend-libvterm")]
        {
            use backend::libvterm::LibvtermBackend;
            test_keyboard::<LibvtermBackend>("libvterm(C)");
            println!();
        }

        #[cfg(feature = "backend-libvtermrs")]
        {
            use backend::libvtermrs::LibvtermrsBackend;
            test_keyboard::<LibvtermrsBackend>("libvtermrs(Rust)");
            println!();
        }

        #[cfg(feature = "backend-ghostty")]
        {
            use backend::ghostty::GhosttyBackend;
            test_keyboard::<GhosttyBackend>("ghostty");
            println!();
        }

        #[cfg(feature = "backend-wezterm")]
        {
            use backend::wezterm::WeztermBackend;
            test_keyboard::<WeztermBackend>("wezterm");
            println!();
        }

        #[cfg(feature = "backend-alacritty")]
        {
            use backend::alacritty::AlacrittyBackend;
            test_keyboard::<AlacrittyBackend>("alacritty");
            println!();
        }

        return;
    }

    println!("=== VT Backend Benchmarks ===\n");

    #[cfg(feature = "backend-libvterm")]
    {
        use backend::libvterm::LibvtermBackend;
        println!("--- LibvtermBackend (C) ---");
        bench_process_input::<LibvtermBackend>("libvterm(C)");
        bench_get_cell::<LibvtermBackend>("libvterm(C)");
        bench_get_rows_batch::<LibvtermBackend>("libvterm(C)");
        bench_large_output::<LibvtermBackend>("libvterm(C)");
        bench_resize::<LibvtermBackend>("libvterm(C)");
        bench_korean_output::<LibvtermBackend>("libvterm(C)");
        bench_korean_cell_extraction::<LibvtermBackend>("libvterm(C)");
        bench_ls_style_output::<LibvtermBackend>("libvterm(C)");
        bench_renderer_prerender_frame::<LibvtermBackend>("libvterm(C)");
        bench_renderer_prerender_frame_large::<LibvtermBackend>("libvterm(C)");
        bench_renderer_render_cells_to_hash::<LibvtermBackend>("libvterm(C)");
        println!();
    }

    #[cfg(feature = "backend-libvtermrs")]
    {
        use backend::libvtermrs::LibvtermrsBackend;
        println!("--- LibvtermrsBackend (Rust) ---");
        bench_process_input::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_get_cell::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_get_rows_batch::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_large_output::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_resize::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_korean_output::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_korean_cell_extraction::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_ls_style_output::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_renderer_prerender_frame::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_renderer_prerender_frame_large::<LibvtermrsBackend>("libvtermrs(Rust)");
        bench_renderer_render_cells_to_hash::<LibvtermrsBackend>("libvtermrs(Rust)");
        println!();
    }

    #[cfg(feature = "backend-ghostty")]
    {
        use backend::ghostty::GhosttyBackend;
        println!("--- GhosttyBackend ---");
        bench_process_input::<GhosttyBackend>("ghostty");
        bench_get_cell::<GhosttyBackend>("ghostty");
        bench_get_rows_batch::<GhosttyBackend>("ghostty");
        bench_large_output::<GhosttyBackend>("ghostty");
        bench_resize::<GhosttyBackend>("ghostty");
        bench_korean_output::<GhosttyBackend>("ghostty");
        bench_korean_cell_extraction::<GhosttyBackend>("ghostty");
        bench_ls_style_output::<GhosttyBackend>("ghostty");
        bench_renderer_prerender_frame::<GhosttyBackend>("ghostty");
        bench_renderer_prerender_frame_large::<GhosttyBackend>("ghostty");
        bench_renderer_render_cells_to_hash::<GhosttyBackend>("ghostty");
        println!();
    }

    #[cfg(feature = "backend-wezterm")]
    {
        use backend::wezterm::WeztermBackend;
        println!("--- WeztermBackend ---");
        bench_process_input::<WeztermBackend>("wezterm");
        bench_get_cell::<WeztermBackend>("wezterm");
        bench_get_rows_batch::<WeztermBackend>("wezterm");
        bench_large_output::<WeztermBackend>("wezterm");
        bench_resize::<WeztermBackend>("wezterm");
        bench_korean_output::<WeztermBackend>("wezterm");
        bench_korean_cell_extraction::<WeztermBackend>("wezterm");
        bench_ls_style_output::<WeztermBackend>("wezterm");
        bench_renderer_prerender_frame::<WeztermBackend>("wezterm");
        bench_renderer_prerender_frame_large::<WeztermBackend>("wezterm");
        bench_renderer_render_cells_to_hash::<WeztermBackend>("wezterm");
        println!();
    }

    #[cfg(feature = "backend-alacritty")]
    {
        use backend::alacritty::AlacrittyBackend;
        println!("--- AlacrittyBackend ---");
        bench_process_input::<AlacrittyBackend>("alacritty");
        bench_get_cell::<AlacrittyBackend>("alacritty");
        bench_get_rows_batch::<AlacrittyBackend>("alacritty");
        bench_large_output::<AlacrittyBackend>("alacritty");
        bench_resize::<AlacrittyBackend>("alacritty");
        bench_korean_output::<AlacrittyBackend>("alacritty");
        bench_korean_cell_extraction::<AlacrittyBackend>("alacritty");
        bench_ls_style_output::<AlacrittyBackend>("alacritty");
        bench_renderer_prerender_frame::<AlacrittyBackend>("alacritty");
        bench_renderer_prerender_frame_large::<AlacrittyBackend>("alacritty");
        bench_renderer_render_cells_to_hash::<AlacrittyBackend>("alacritty");
        println!();
    }

    #[cfg(not(any(
        feature = "backend-libvterm",
        feature = "backend-libvtermrs",
        feature = "backend-ghostty",
        feature = "backend-wezterm",
        feature = "backend-alacritty"
    )))]
    {
        println!("No backends enabled. Run with --features backend-libvterm, --features backend-libvtermrs, --features backend-ghostty, --features backend-wezterm, or --features backend-alacritty");
    }
}

#[path = "../src/frame_protocol.rs"]
mod frame_protocol;

fn bench_server_serialization() {
    use frame_protocol::{
        BinaryCell, BinaryCellAttrs, BinaryColor, BinaryFrameData, BinaryRowData, BinaryTermEvent,
    };
    use serde::{Deserialize, Serialize};
    use xxhash_rust::xxh3::xxh3_64;

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct JsonCellAttrs {
        #[serde(rename = "B", skip_serializing_if = "is_false")]
        bold: bool,
        #[serde(rename = "I", skip_serializing_if = "is_false")]
        italic: bool,
        #[serde(rename = "U", skip_serializing_if = "is_false")]
        underline: bool,
    }

    fn is_false(b: &bool) -> bool {
        !*b
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    #[serde(tag = "t")]
    enum JsonColor {
        #[serde(rename = "D")]
        Default,
        #[serde(rename = "I")]
        Indexed {
            #[serde(rename = "i")]
            index: u8,
        },
        #[serde(rename = "R")]
        Rgb { r: u8, g: u8, b: u8 },
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct JsonCell {
        #[serde(rename = "c")]
        char: char,
        #[serde(rename = "f")]
        fg: JsonColor,
        #[serde(rename = "b")]
        bg: JsonColor,
        #[serde(rename = "a")]
        attrs: JsonCellAttrs,
        #[serde(rename = "w")]
        width: u8,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct JsonRowData {
        #[serde(rename = "i")]
        index: u16,
        #[serde(rename = "h")]
        hash: u64,
        #[serde(rename = "c")]
        cells: Vec<JsonCell>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize)]
    struct JsonFrameData {
        #[serde(rename = "r")]
        rows: Vec<JsonRowData>,
        #[serde(rename = "cr")]
        cursor_row: u16,
        #[serde(rename = "cc")]
        cursor_col: u16,
        #[serde(rename = "cv")]
        cursor_visible: bool,
        #[serde(rename = "nr")]
        num_rows: u16,
        #[serde(rename = "nc")]
        num_cols: u16,
        #[serde(rename = "full")]
        is_full_frame: bool,
    }

    println!("=== Server Serialization Benchmarks ===\n");

    let rows: u16 = 24;
    let cols: u16 = 80;

    let json_rows: Vec<JsonRowData> = (0..rows)
        .map(|row_idx| {
            let cells: Vec<JsonCell> = (0..cols)
                .map(|col| JsonCell {
                    char: if col % 10 == 0 { 'X' } else { ' ' },
                    fg: if col % 5 == 0 {
                        JsonColor::Rgb {
                            r: 255,
                            g: 128,
                            b: 64,
                        }
                    } else {
                        JsonColor::Default
                    },
                    bg: JsonColor::Default,
                    attrs: JsonCellAttrs {
                        bold: col % 7 == 0,
                        italic: false,
                        underline: false,
                    },
                    width: 1,
                })
                .collect();
            JsonRowData {
                index: row_idx,
                hash: row_idx as u64 * 12345,
                cells,
            }
        })
        .collect();

    let json_frame = JsonFrameData {
        rows: json_rows,
        cursor_row: 0,
        cursor_col: 0,
        cursor_visible: true,
        num_rows: rows,
        num_cols: cols,
        is_full_frame: true,
    };

    let binary_rows: Vec<BinaryRowData> = (0..rows)
        .map(|row_idx| {
            let cells: Vec<BinaryCell> = (0..cols)
                .map(|col| BinaryCell {
                    char_code: if col % 10 == 0 {
                        'X' as u32
                    } else {
                        ' ' as u32
                    },
                    extra_chars: Vec::new(),
                    fg: if col % 5 == 0 {
                        BinaryColor::Rgb(255, 128, 64)
                    } else {
                        BinaryColor::Default
                    },
                    bg: BinaryColor::Default,
                    attrs: BinaryCellAttrs {
                        bold: col % 7 == 0,
                        dim: false,
                        italic: false,
                        underline: false,
                        underline_style: 0,
                        underline_color: None,
                        blink: false,
                        reverse: false,
                        strikethrough: false,
                        hidden: false,
                    },
                    width: 1,
                })
                .collect();
            BinaryRowData {
                index: row_idx,
                hash: row_idx as u64 * 12345,
                cells,
            }
        })
        .collect();

    let binary_frame = BinaryFrameData {
        rows: binary_rows,
        cursor_row: 0,
        cursor_col: 0,
        cursor_visible: true,
        title: None,
        directory: None,
        num_rows: rows,
        num_cols: cols,
        is_full_frame: true,
        events: vec![],
    };

    println!("--- Full Frame Serialization (24x80 = 1920 cells) ---");

    let iterations = 1000;

    let start = Instant::now();
    let mut json_size = 0;
    for _ in 0..iterations {
        let json = serde_json::to_string(&json_frame).unwrap();
        json_size = json.len();
    }
    let json_elapsed = start.elapsed();

    let start = Instant::now();
    let mut rkyv_size = 0;
    for _ in 0..iterations {
        let bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&binary_frame).unwrap();
        rkyv_size = bytes.len();
    }
    let rkyv_elapsed = start.elapsed();

    println!(
        "JSON:  {} iterations in {:?} ({:.2} ops/sec), size: {} bytes",
        iterations,
        json_elapsed,
        iterations as f64 / json_elapsed.as_secs_f64(),
        json_size
    );
    println!(
        "rkyv:  {} iterations in {:?} ({:.2} ops/sec), size: {} bytes",
        iterations,
        rkyv_elapsed,
        iterations as f64 / rkyv_elapsed.as_secs_f64(),
        rkyv_size
    );
    println!(
        "Speedup: {:.1}x faster, {:.1}% smaller",
        json_elapsed.as_secs_f64() / rkyv_elapsed.as_secs_f64(),
        (1.0 - rkyv_size as f64 / json_size as f64) * 100.0
    );
    println!();

    println!("--- Row Hash Calculation (xxh3) ---");

    let row_data: Vec<u8> = (0..cols)
        .flat_map(|col| {
            let mut buf = Vec::with_capacity(16);
            buf.extend_from_slice(&(col as u32).to_le_bytes());
            buf.push(1);
            buf.push(0);
            buf.push(0);
            buf
        })
        .collect();

    let hash_iterations = 100_000;
    let start = Instant::now();
    for _ in 0..hash_iterations {
        let _ = xxh3_64(&row_data);
    }
    let elapsed = start.elapsed();

    println!(
        "xxh3:  {} iterations in {:?} ({:.2}M ops/sec)",
        hash_iterations,
        elapsed,
        hash_iterations as f64 / 1_000_000.0 / elapsed.as_secs_f64()
    );
    println!();

    println!("--- Diff Frame (5 changed rows out of 24) ---");

    let diff_json_rows: Vec<JsonRowData> = (0..5)
        .map(|i| {
            let row_idx = i * 5;
            let cells: Vec<JsonCell> = (0..cols)
                .map(|col| JsonCell {
                    char: 'A',
                    fg: JsonColor::Default,
                    bg: JsonColor::Default,
                    attrs: JsonCellAttrs {
                        bold: false,
                        italic: false,
                        underline: false,
                    },
                    width: 1,
                })
                .collect();
            JsonRowData {
                index: row_idx,
                hash: row_idx as u64 * 12345,
                cells,
            }
        })
        .collect();

    let diff_json_frame = JsonFrameData {
        rows: diff_json_rows,
        cursor_row: 0,
        cursor_col: 0,
        cursor_visible: true,
        num_rows: rows,
        num_cols: cols,
        is_full_frame: false,
    };

    let diff_binary_rows: Vec<BinaryRowData> = (0..5)
        .map(|i| {
            let row_idx = i * 5;
            let cells: Vec<BinaryCell> = (0..cols)
                .map(|_| BinaryCell {
                    char_code: 'A' as u32,
                    extra_chars: Vec::new(),
                    fg: BinaryColor::Default,
                    bg: BinaryColor::Default,
                    attrs: BinaryCellAttrs {
                        bold: false,
                        dim: false,
                        italic: false,
                        underline: false,
                        underline_style: 0,
                        underline_color: None,
                        blink: false,
                        reverse: false,
                        strikethrough: false,
                        hidden: false,
                    },
                    width: 1,
                })
                .collect();
            BinaryRowData {
                index: row_idx,
                hash: row_idx as u64 * 12345,
                cells,
            }
        })
        .collect();

    let diff_binary_frame = BinaryFrameData {
        rows: diff_binary_rows,
        cursor_row: 0,
        cursor_col: 0,
        cursor_visible: true,
        title: None,
        directory: None,
        num_rows: rows,
        num_cols: cols,
        is_full_frame: false,
        events: vec![],
    };

    let start = Instant::now();
    let mut diff_json_size = 0;
    for _ in 0..iterations {
        let json = serde_json::to_string(&diff_json_frame).unwrap();
        diff_json_size = json.len();
    }
    let diff_json_elapsed = start.elapsed();

    let start = Instant::now();
    let mut diff_rkyv_size = 0;
    for _ in 0..iterations {
        let bytes = rkyv::to_bytes::<rkyv::rancor::Error>(&diff_binary_frame).unwrap();
        diff_rkyv_size = bytes.len();
    }
    let diff_rkyv_elapsed = start.elapsed();

    println!(
        "JSON:  {} iterations in {:?} ({:.2} ops/sec), size: {} bytes",
        iterations,
        diff_json_elapsed,
        iterations as f64 / diff_json_elapsed.as_secs_f64(),
        diff_json_size
    );
    println!(
        "rkyv:  {} iterations in {:?} ({:.2} ops/sec), size: {} bytes",
        iterations,
        diff_rkyv_elapsed,
        iterations as f64 / diff_rkyv_elapsed.as_secs_f64(),
        diff_rkyv_size
    );
    println!(
        "Speedup: {:.1}x faster, {:.1}% smaller",
        diff_json_elapsed.as_secs_f64() / diff_rkyv_elapsed.as_secs_f64(),
        (1.0 - diff_rkyv_size as f64 / diff_json_size as f64) * 100.0
    );
}
