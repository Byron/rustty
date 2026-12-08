use rustty_vt::{ScrollbackLimits, Selection, SemanticContent, Terminal};

#[test]
fn index_scrolling_preserves_complete_row_metadata() {
    let mut corpus = Terminal::new(80, 24, 10);
    corpus.feed(b"\x1b[5W\x1b[4r\x1b[\t33BhD");
    assert!(corpus.screen().row(22).wrapped);

    for mode in ["primary", "no-history", "alternate"] {
        for command in [b"\n".as_slice(), b"\x1bD", b"\x1bE"] {
            let mut terminal = Terminal::new(8, 4, 10);
            if mode == "no-history" {
                terminal.set_limits(ScrollbackLimits::NONE);
            } else if mode == "alternate" {
                terminal.feed(b"\x1b[?47h");
            }
            terminal.feed(b"abcdefghijklmnopqrstuvwxy\x1b[2;4r\x1b[4;3H\x1b[44m");
            let detached = terminal.screen().snapshot_viewport();
            let before: Vec<_> = detached.rows().collect();
            let before_cells = serde_json::to_value(terminal.screen()).unwrap()["rows"].clone();
            terminal.feed(command);
            let after_cells = serde_json::to_value(terminal.screen()).unwrap()["rows"].clone();
            let after: Vec<_> = terminal.screen().rows().collect();
            for row in 1..3 {
                assert_eq!(
                    after_cells[row]["cells"],
                    before_cells[row + 1]["cells"],
                    "{mode}"
                );
                assert_eq!(after[row].wrapped, before[row + 1].wrapped, "{mode}");
                assert_eq!(
                    after[row].wrap_continuation,
                    before[row + 1].wrap_continuation,
                    "{mode}"
                );
            }
            assert!(!after[3].wrapped && !after[3].wrap_continuation);
            assert!(
                after[3]
                    .cells
                    .iter()
                    .enumerate()
                    .all(|(col, cell)| cell.codepoint().is_none()
                        && after[3].style(col).background == rustty_vt::screen::Color::Indexed(4))
            );
        }
    }
}

#[test]
fn index_scrolling_moves_pins_and_clamps_erased_page_start() {
    for (cols, rows, top, bottom, history) in [
        (8, 1, 0, 0, false),
        (8, 4, 0, 3, false),
        (8, 4, 1, 3, false),
        (8, 4, 0, 3, true),
        (1024, 48, 0, 47, false),
        (1024, 48, 45, 47, false),
        (1024, 48, 46, 47, false),
    ] {
        let mut terminal = Terminal::with_limits(cols, rows, ScrollbackLimits::NONE);
        if history {
            terminal.feed(b"A\x1b[22J");
        }
        let offset = terminal.screen().history_len();
        let original = (0..usize::from(rows))
            .map(|row| terminal.screen().point(offset + row, 2).unwrap())
            .collect::<Vec<_>>();
        let pins = original
            .iter()
            .map(|&point| terminal.screen_mut().track(point))
            .collect::<Vec<_>>();
        terminal.screen_mut().selection = Some(Selection {
            start: original[top],
            end: original[bottom],
            rectangular: false,
        });
        let page_start = terminal
            .screen()
            .page_allocations()
            .scan(0, |start, page| {
                let range = *start..*start + usize::from(page.rows);
                *start = range.end;
                Some(range)
            })
            .find(|range| range.contains(&(offset + top)))
            .unwrap()
            .start;
        terminal.feed(
            format!(
                "\x1b[{};{}r\x1b[{};3H\x1bD",
                top + 1,
                bottom + 1,
                bottom + 1
            )
            .as_bytes(),
        );
        let screen = terminal.screen();
        for (row, pin) in pins.iter().enumerate() {
            let expected = if rows == 1 {
                screen.point(offset + row, 2)
            } else if row == top {
                if offset + top == page_start {
                    screen.point(offset + top, 0)
                } else {
                    screen.point(offset + top - 1, 2)
                }
            } else {
                screen.point(offset + row - usize::from(row > top && row <= bottom), 2)
            };
            assert_eq!(
                screen.resolve(*pin),
                expected,
                "{cols}/{top}/{row}/{history}"
            );
        }
        let selection = screen.selection.unwrap();
        assert_eq!(Some(selection.start), screen.resolve(pins[top]));
        assert_eq!(Some(selection.end), screen.resolve(pins[bottom]));
    }
}

#[test]
fn full_width_line_shifts_keep_wraps_between_rows_that_move_together() {
    let down = [(false, false), (true, false), (true, true), (false, true)];
    for (command, expected) in [
        ("\x1b[L", down),
        (
            "\x1b[M",
            [(true, false), (false, true), (false, false), (false, false)],
        ),
        ("\x1b[T", down),
        ("\x1b[2;4r\x1b[S", [(false, false); 4]),
    ] {
        let mut terminal = Terminal::new(8, 4, 10);
        terminal.feed(b"abcdefghijklmnopqr\r\nlast\x1b[H");
        terminal.feed(command.as_bytes());
        let wraps: Vec<_> = terminal
            .screen()
            .rows()
            .map(|row| (row.wrapped, row.wrap_continuation))
            .collect();
        assert_eq!(wraps, expected, "{command:?}");
    }
    let mut terminal = Terminal::new(8, 4, 10);
    terminal.feed(b"abcdefghijklmnopqr\r\nlast\x1b[S");
    assert!(terminal.screen().physical_row(0).wrapped);
    assert!(terminal.screen().row(0).wrapped);
}

#[test]
fn scroll_up_without_history_preserves_pins_and_detaches_partial_regions() {
    for bottom in [3, 4] {
        let mut terminal = Terminal::with_limits(8, 4, ScrollbackLimits::NONE);
        terminal.feed(b"abcdefghijklmnopqrstuvwxy");
        let start = terminal.screen().point(0, 2).unwrap();
        let tracked = terminal.screen_mut().track(start);
        terminal.feed(format!("\x1b[1;{bottom}r\x1b[S").as_bytes());
        let screen = terminal.screen();
        assert!(screen.history().next().is_none());
        assert_eq!(screen.resolve(tracked), screen.point(0, 2));
        assert_eq!(&*screen.cell_text(screen.row(0), 2), "k");
        assert!(screen.row(0).wrapped);
        assert_eq!(screen.row(0).wrap_continuation, bottom == 4);
        assert_eq!(
            &*screen.cell_text(screen.row(3), 0),
            if bottom == 3 { "y" } else { "" }
        );
    }
}

#[test]
fn partial_width_line_shifts_preserve_row_wrap_metadata() {
    for command in b"LMST" {
        let mut terminal = Terminal::new(8, 4, 10);
        terminal.feed(b"abcdefghijklmnopqr\r\nlast\x1b[?69h\x1b[3;6s\x1b[1;3H");
        let wraps: Vec<_> = terminal
            .screen()
            .rows()
            .map(|row| (row.wrapped, row.wrap_continuation))
            .collect();
        terminal.feed(&[0x1b, b'[', *command]);
        assert_eq!(
            terminal
                .screen()
                .rows()
                .map(|row| (row.wrapped, row.wrap_continuation))
                .collect::<Vec<_>>(),
            wraps
        );
    }
}

#[test]
fn partial_line_shifts_keep_prompt_marks_from_both_rows() {
    for cross_page in [false, true] {
        for (command, margins, prompt, expected) in [
            ('L', "3;10", 4, 4),
            ('L', "1;8", 3, 4),
            ('M', "3;10", 3, 3),
            ('M', "1;8", 4, 3),
        ] {
            let mut terminal = Terminal::new(10, 5, 100_000);
            if cross_page {
                let first = terminal.screen().page_allocations().next().unwrap();
                terminal.feed(&b"\n".repeat(usize::from(first.capacity.rows) + 1));
                assert_eq!(terminal.screen().page_allocations().count(), 2);
            }
            terminal.feed(format!("\x1b[{prompt};1H\x1b]133;A\x07$ \x1b]133;C\x07\x1b[?69h\x1b[{margins}s\x1b[3;3H\x1b[{command}").as_bytes());
            let row = terminal.screen().row(expected - 1);
            assert_eq!(row.semantic, SemanticContent::Prompt);
            assert_eq!(row.cells[0].semantic(), SemanticContent::Prompt);
        }
    }
}

#[test]
fn moving_rows_removes_orphaned_wide_wrap_padding() {
    let mut terminal = Terminal::new(8, 4, 10);
    terminal.feed("\x1b[8G界".as_bytes());
    let mut whole = terminal.clone();
    whole.feed(b"\x1b[T");
    assert!(whole.screen().row(1).cells[7].spacer_head());
    terminal.feed(b"\x1b[2;4r\x1b[T");
    assert!(!terminal.screen().row(0).cells[7].spacer_head());
    assert_eq!(
        &*terminal.screen().cell_text(terminal.screen().row(2), 0),
        "界"
    );
}

#[test]
fn margin_splits_clear_wide_text_and_preserve_surviving_attributes() {
    for command in b"LMST" {
        let mut terminal = Terminal::new(8, 4, 10);
        terminal.feed(b"\x1b[31;44m\x1b]8;id=wide;uri\x1b\\");
        for row in 1..=4 {
            terminal.feed(format!("\x1b[{row};1Ha界b界cd").as_bytes());
        }
        let detached = terminal.screen().snapshot_viewport();
        let before = detached.row(0);
        terminal.feed(b"\x1b[?69h\x1b[3;5s\x1b[1;3H");
        terminal.feed(&[0x1b, b'[', *command]);
        for row in terminal.screen().rows() {
            for col in [1, 5] {
                let cell = &row.cells[col];
                assert!(cell.codepoint().is_none());
                assert_eq!(cell.width(), 1);
                assert_eq!(row.style(col), before.style(col));
                assert_eq!(
                    row.hyperlink(col).and_then(|link| link.id.as_ref()),
                    before.hyperlink(col).and_then(|link| link.id.as_ref())
                );
            }
        }
    }
}
