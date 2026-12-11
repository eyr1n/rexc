use ghostty_vt::Terminal;
use ghostty_vt::snapshot::{Scan, Scanner};

fn fixture(name: &str) -> Vec<u8> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../testdata/");
    std::fs::read(format!("{path}{name}")).unwrap()
}

/// Feed the stream in small pieces, as WebSocket messages would arrive.
fn scan_in_chunks(stream: &[u8], chunk: usize) -> usize {
    let mut scanner = Scanner::new();
    let mut end = 0;
    while end < stream.len() {
        end = (end + chunk).min(stream.len());
        match scanner.scan(&stream[..end]) {
            Scan::Incomplete => continue,
            Scan::Complete(n) => return n,
            Scan::Invalid(why) => panic!("invalid: {why}"),
        }
    }
    panic!("snapshot never completed");
}

#[test]
fn scanner_agrees_with_decoder() {
    for name in ["stream-empty.bin", "stream-scrollback.bin"] {
        let stream = fixture(name);
        let (_, consumed) = Terminal::from_snapshot(&stream).unwrap();
        for chunk in [1, 7, 64, 4096, usize::MAX / 2] {
            assert_eq!(scan_in_chunks(&stream, chunk), consumed, "{name} chunk {chunk}");
        }
    }
}

#[test]
fn restores_scrollback_and_follows_output() {
    let stream = fixture("stream-scrollback.bin");
    let n = scan_in_chunks(&stream, 4096);
    let (mut term, _) = Terminal::from_snapshot(&stream[..n]).unwrap();
    term.write(&stream[n..]);
    let text = term.plain_text().unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines.contains(&"1"), "scrollback start missing");
    assert!(lines.contains(&"300"));
    assert!(text.contains("green 日本語 😀 wide"));
    assert!(text.contains("hello-red"));
}

#[test]
fn rejects_non_snapshot() {
    assert_eq!(Scanner::new().scan(b"hello world"), Scan::Invalid("bad magic"));
    assert_eq!(Scanner::new().scan(b"GHOST"), Scan::Incomplete);
}

#[test]
fn render_state_reports_cells_styles_and_cursor() {
    use ghostty_vt::render::{Color, RenderState, Width, flags};
    let mut term = Terminal::new(20, 3).unwrap();
    term.write("a\x1b[1;31mB\x1b[0m日\x1b[38;2;1;2;3mx\x1b[0m\r\n\x1b[?2004h".as_bytes());
    let mut rs = RenderState::new().unwrap();
    rs.update(&mut term).unwrap();
    assert_eq!(rs.size(), (20, 3));
    let mut row0 = Vec::new();
    rs.for_each_cell(|x, y, c| {
        if y == 0 && x < 6 {
            row0.push((c.text.to_owned(), c.width, c.style));
        }
    })
    .unwrap();
    assert_eq!(row0[0].0, "a");
    assert_eq!(row0[1].0, "B");
    assert_eq!(row0[1].2.fg, Color::Palette(1));
    assert!(row0[1].2.has(flags::BOLD));
    assert_eq!((row0[2].0.as_str(), row0[2].1), ("日", Width::Wide));
    assert_eq!(row0[3].1, Width::SpacerTail);
    assert_eq!(row0[4].2.fg, Color::Rgb(1, 2, 3));
    let cur = rs.cursor().unwrap();
    assert_eq!((cur.x, cur.y), (0, 1));
    assert!(term.mode(2004, false));
    assert!(!term.mode(1, false));
}

#[test]
fn scrollback_viewport_title_and_screens() {
    let mut term = Terminal::new(10, 3).unwrap();
    term.write(b"\x1b]2;hello title\x07");
    for i in 0..20 {
        term.write(format!("line{i}\r\n").as_bytes());
    }
    assert_eq!(term.title(), "hello title");
    assert!(term.viewport_at_bottom());
    term.scroll(-5);
    assert!(!term.viewport_at_bottom());
    term.scroll_to_bottom();
    assert!(term.viewport_at_bottom());
    assert!(!term.alternate_screen());
    term.write(b"\x1b[?1049h\x1b[?1000h");
    assert!(term.alternate_screen());
    assert!(term.mouse_tracking());
}

#[test]
fn selection_gestures_and_copy() {
    use ghostty_vt::{Geometry, Pointer};
    let mut term = Terminal::new(20, 4).unwrap();
    term.write(b"hello world\r\nsecond line here");
    // Press at a cell's left edge, drag to the right edge: a cell counts once
    // the pointer passes its middle, as in Ghostty.
    let at = |col: u16, row: u16| Pointer { col, row, x: col as f64 * 10.0 + 1.0, y: row as f64 * 20.0 + 10.0 };
    let to = |col: u16, row: u16| Pointer { col, row, x: col as f64 * 10.0 + 9.0, y: row as f64 * 20.0 + 10.0 };
    let geo = Geometry { columns: 20, cell_width: 10, padding_left: 0, height: 80 };

    // Drag from "world" on row 0 to "second" on row 1.
    term.select_press(at(6, 0), 1_000_000_000, 500_000_000, 10.0).unwrap();
    term.select_drag(to(5, 1), geo, false).unwrap();
    term.select_release(Some(to(5, 1))).unwrap();
    assert_eq!(term.selection_text().as_deref(), Some("world\nsecond"));

    let mut rs = ghostty_vt::render::RenderState::new().unwrap();
    rs.update(&mut term).unwrap();
    let mut selected = Vec::new();
    rs.for_each_cell(|x, y, c| if c.selected { selected.push((x, y)) }).unwrap();
    assert!(selected.contains(&(6, 0)) && selected.contains(&(5, 1)) && !selected.contains(&(6, 1)));

    // A double click selects a word; a single click clears.
    term.select_press(at(1, 1), 2_000_000_000, 500_000_000, 10.0).unwrap();
    term.select_release(Some(at(1, 1))).unwrap();
    term.select_press(at(1, 1), 2_100_000_000, 500_000_000, 10.0).unwrap();
    term.select_release(Some(at(1, 1))).unwrap();
    assert_eq!(term.selection_text().as_deref(), Some("second"));
    term.select_press(at(1, 1), 5_000_000_000, 500_000_000, 10.0).unwrap();
    assert_eq!(term.selection_text(), None);
}

#[test]
fn clipboard_writes_from_osc52() {
    use ghostty_vt::{ClipboardTarget, ClipboardWrite};
    let mut term = Terminal::new(20, 4).unwrap();
    // "hello world" and "sel" in base64, to the clipboard and primary.
    term.write(b"\x1b]52;c;aGVsbG8gd29ybGQ=\x1b\\");
    term.write(b"\x1b]52;p;c2Vs\x07");
    // A read request isn't a write.
    term.write(b"\x1b]52;c;?\x1b\\");
    assert_eq!(
        term.take_clipboard_writes(),
        vec![
            ClipboardWrite { target: ClipboardTarget::Standard, text: "hello world".into() },
            ClipboardWrite { target: ClipboardTarget::Primary, text: "sel".into() },
        ]
    );
    assert!(term.take_clipboard_writes().is_empty());

    // A terminal restored from a snapshot gets them too, after moving.
    let stream = fixture("stream-empty.bin");
    let n = scan_in_chunks(&stream, 4096);
    let (term, _) = Terminal::from_snapshot(&stream[..n]).unwrap();
    let mut moved = Box::new(term);
    moved.write(b"\x1b]52;c;aGk=\x07");
    assert_eq!(moved.take_clipboard_writes().len(), 1);
}
