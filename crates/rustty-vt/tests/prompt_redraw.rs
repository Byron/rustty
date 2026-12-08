use rustty_vt::{Color, SemanticContent, Terminal, snapshot};

#[test]
fn resizing_applies_all_none_and_last_prompt_redraw_policies() {
    for policy in ["1", "0", "last"] {
        let mut terminal = Terminal::new(16, 4, 20);
        terminal.feed(format!("\x1b]133;A;redraw={policy}\x07").as_bytes());
        terminal.feed(b"\x1b[31;44m\x1bVfirst\r\nsecond\x1b]133;B\x07input");
        let metadata: Vec<_> = terminal
            .screen()
            .rows()
            .map(|row| (row.semantic, row.wrapped, row.wrap_continuation))
            .collect();
        let bytes = snapshot::encode_to_vec(&terminal).unwrap();
        let mut terminal = snapshot::decode(bytes.as_slice(), Default::default()).unwrap();
        terminal.resize(20, 4);
        assert_eq!(
            terminal.screen().row_text(terminal.screen().row(0)),
            if policy == "1" { "" } else { "first" }
        );
        assert_eq!(
            terminal.screen().row_text(terminal.screen().row(1)),
            if policy == "0" { "secondinput" } else { "" }
        );
        assert_eq!(terminal.screen().cursor.style.background, Color::Indexed(4));
        assert_eq!(terminal.screen().cursor.semantic, SemanticContent::Input);
        if policy != "0" {
            assert!(
                terminal
                    .screen()
                    .row(1)
                    .cells
                    .iter()
                    .enumerate()
                    .all(|(col, cell)| {
                        terminal.screen().row(1).style(col).background == Color::Default
                            && !cell.protected()
                    })
            );
        }
        assert_eq!(
            terminal
                .screen()
                .rows()
                .map(|row| (row.semantic, row.wrapped, row.wrap_continuation))
                .collect::<Vec<_>>(),
            metadata
        );
    }
}

#[test]
fn primary_prompt_redraw_runs_while_the_alternate_screen_is_active() {
    let mut terminal = Terminal::new(16, 4, 20);
    terminal.feed(b"\x1b]133;A\x07prompt\x1b[?1049hALT");
    terminal.resize(20, 4);
    assert!(
        terminal
            .primary_screen()
            .row_text(terminal.primary_screen().row(0))
            .is_empty()
    );
    assert!(
        terminal
            .screen()
            .row_text(terminal.screen().row(0))
            .contains("ALT")
    );

    let mut terminal = Terminal::new(16, 4, 20);
    terminal.feed(b"\x1b[?1049h\x1b]133;A\x07prompt");
    terminal.resize(20, 4);
    assert_eq!(
        terminal.screen().row_text(terminal.screen().row(0)),
        "prompt"
    );
}

#[test]
fn last_redraw_clears_unmarked_input_and_same_size_resize_keeps_it() {
    for policy in ["1", "last"] {
        let mut terminal = Terminal::new(16, 4, 20);
        terminal.feed(
            format!("\x1b]133;A;redraw={policy}\x07\x1b]133;C\x07\x1b[2J\x1b]133;B\x07input")
                .as_bytes(),
        );
        terminal.resize(16, 4);
        assert_eq!(
            terminal.screen().row_text(terminal.screen().row(0)),
            "input"
        );
        terminal.resize(20, 4);
        assert_eq!(
            terminal.screen().row_text(terminal.screen().row(0)),
            if policy == "last" { "" } else { "input" }
        );
    }
}

#[test]
fn all_redraw_reaches_prompt_history_and_rows_below_the_cursor() {
    let mut terminal = Terminal::new(16, 3, 20);
    terminal.feed(b"\x1b]133;A\x07first\r\nsecond\r\nthird\r\nfourth\r\nfifth");
    terminal.resize(20, 3);
    assert!(terminal.screen().history().next().is_some());
    assert!(
        terminal
            .screen()
            .all_rows()
            .all(|row| terminal.screen().row_text(row).is_empty())
    );

    let mut terminal = Terminal::new(16, 4, 20);
    terminal.feed(b"\x1b]133;A\x07prompt\x1b[4;1Hbelow\x1b[1;3H");
    terminal.resize(20, 4);
    assert!(
        terminal
            .screen()
            .all_rows()
            .all(|row| terminal.screen().row_text(row).is_empty())
    );
}

#[test]
fn width_changes_keep_the_prompt_height_for_shell_redraw() {
    let two_lines = b"out\r\n\x1b]133;A;cl=line\x07LLLLLLLLLLLLLLLLLLLR\r\n\x1b]133;P;k=s\x07> \x1b]133;B\x07ls";
    let one_line = b"out\r\n\x1b]133;A;cl=line\x07user@host ~/d $ \x1b]133;B\x07echo";
    let last_line =
        b"out\r\n\x1b]133;A;redraw=last;cl=line\x07first\r\n\x1b]133;P;k=s\x07abcdefghij";
    let wrapped =
        b"out\r\n\x1b]133;A;redraw=last;cl=line\x07first\r\n\x1b]133;P;k=s\x07abcdefghijklmno";
    let cases: &[(&[u8], u16, u16, &str, usize, usize)] = &[
        (two_lines, 20, 15, "out", 4, 2),
        (two_lines, 20, 25, "out", 4, 2),
        (one_line, 30, 8, "out", 7, 1),
        (one_line, 30, 40, "out", 20, 1),
        (last_line, 12, 6, "out\nfirst", 5, 2),
        (wrapped, 12, 20, "out\nfirst\nabcdefghijkl", 3, 3),
        (wrapped, 12, 6, "out\nfirst\nabcdef\nghijkl", 3, 3),
    ];
    for &(input, old_width, width, expected, col, row) in cases {
        let mut terminal = Terminal::new(old_width, 6, 20);
        terminal.feed(input);
        terminal.resize(width, 6);
        let screen = terminal.screen();
        let text = screen
            .all_rows()
            .map(|row| screen.row_text(row))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(text.trim_end(), expected, "width {old_width} to {width}");
        assert_eq!(
            (screen.cursor.col, screen.cursor.row),
            (col, row),
            "width {old_width} to {width}"
        );
    }
}

#[test]
fn width_changes_keep_the_start_of_a_previous_wrapped_prompt() {
    let mut terminal = Terminal::new(10, 8, 20);
    terminal.feed(b"out\r\n\x1b]133;A;cl=line\x07P1-abcdefghijk$ \x1b]133;B\x07\r\n\x1b]133;D;0\x07\x1b]133;A;cl=line\x07P2-abcdefghijk$ \x1b]133;B\x07ls");
    terminal.resize(30, 8);
    let screen = terminal.screen();
    assert_eq!(screen.row_text(screen.row(1)), "P1-abcdefghijk$");
    assert_eq!(screen.row(1).semantic, SemanticContent::Prompt);
    assert_eq!(screen.row(2).semantic, SemanticContent::Prompt);
    assert_eq!(screen.row_text(screen.row(2)), "");
}

#[test]
fn repeated_resizes_leave_room_for_the_same_shell_redraw() {
    let mut terminal = Terminal::new(80, 10, 20);
    for (i, width) in [80, 60, 80, 60, 80, 100, 80, 40, 80]
        .into_iter()
        .enumerate()
    {
        terminal.resize(width, 10);
        let start = if i == 0 {
            "out\r\n"
        } else {
            "\r\r\x1b[A\x1b[J"
        };
        let padding = usize::from(width) - "LEFTRIGHT".len();
        terminal.feed(
            format!("{start}\x1b]133;A;cl=line\x07LEFT{pad:padding$}RIGHT\r\n\x1b]133;P;k=s\x07> \x1b]133;B\x07ls", pad = "").as_bytes(),
        );
        let screen = terminal.screen();
        let text: String = screen.all_rows().map(|row| screen.row_text(row)).collect();
        assert_eq!(text.matches("out").count(), 1);
        assert_eq!(text.matches("LEFT").count(), 1);
        assert_eq!(screen.cursor.row, 2);
    }
}
