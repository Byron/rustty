use rustty_vt::{
    Selection, Terminal,
    formatter::{CodepointMap, Content, Format, Options, Replacement, TerminalExtra},
};

#[test]
fn selection_formats_preserve_styles_utf8_bytes_and_leave_the_terminal_unchanged() {
    let mut terminal = Terminal::new(8, 3, 100);
    terminal.feed("\x1b[1;31mA界\r\n\x1b[0mé<&\"".as_bytes());
    let screen = terminal.screen();
    let selection = Selection {
        start: screen.point(0, 0).unwrap(),
        end: screen.point(1, 3).unwrap(),
        rectangular: false,
    };
    let before = rustty_vt::snapshot::encode_to_vec(&terminal).unwrap();
    let plain = terminal
        .format_selection(selection, Options::default())
        .unwrap();
    assert_eq!(plain, "A界\né<&\"".as_bytes());
    let vt = terminal
        .format_selection(
            selection,
            Options {
                emit: Format::Vt,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        vt.windows(b"\x1b[0m\x1b[1m\x1b[38;5;1m".len())
            .any(|bytes| bytes == b"\x1b[0m\x1b[1m\x1b[38;5;1m")
    );
    let html = terminal
        .format_selection(
            selection,
            Options {
                emit: Format::Html,
                ..Default::default()
            },
        )
        .unwrap();
    assert!(
        String::from_utf8(html)
            .unwrap()
            .contains("&#233;&lt;&amp;&quot;")
    );
    assert_eq!(
        rustty_vt::snapshot::encode_to_vec(&terminal).unwrap(),
        before
    );
    assert!(terminal.screen().selection.is_none());
}

#[test]
fn full_exports_include_history_and_preserve_wrapped_rows_by_default() {
    let mut terminal = Terminal::new(4, 2, 100);
    terminal.feed(b"abcdefghi");
    let mut formatter = terminal.screen().formatter(Format::Plain);
    assert_eq!(formatter.format().unwrap(), b"abcd\nefgh\ni");
    formatter.options.unwrap = true;
    assert_eq!(formatter.format().unwrap(), b"abcdefghi");
    formatter.content = Content::None;
    assert!(formatter.format().unwrap().is_empty());
}

#[test]
fn byte_maps_cover_utf8_escapes_replacements_and_terminal_extras() {
    let mut terminal = Terminal::new(8, 3, 100);
    terminal.feed("A  \x1b[31mé\x1b[0m\r\nZ".as_bytes());
    let screen = terminal.screen();
    let (bytes, map) = screen.formatter(Format::Plain).format_with_map().unwrap();
    assert_eq!(bytes, "A  é\nZ".as_bytes());
    let expected = [(0, 0), (2, 0), (1, 0), (3, 0), (3, 0), (3, 0), (0, 1)];
    assert_eq!(map.len(), expected.len());
    for (offset, (x, y)) in expected.into_iter().enumerate() {
        assert_eq!(map.point(offset), screen.point(y, x));
    }
    assert!(map.get(bytes.len()).is_none());
    assert!(map.point(usize::MAX).is_none());

    let replacements = [CodepointMap {
        range: ['é', 'é'],
        replacement: Replacement::String("<&é"),
    }];
    for (emit, text) in [(Format::Vt, "<&é"), (Format::Html, "&lt;&amp;&#233;")] {
        let mut formatter = terminal.formatter(emit);
        formatter.options.codepoint_map = &replacements;
        formatter.extra = TerminalExtra::ALL;
        let (bytes, map) = formatter.format_with_map().unwrap();
        assert_eq!(bytes, formatter.format().unwrap());
        assert_eq!(bytes.len(), map.len());
        let start = bytes
            .windows(text.len())
            .position(|bytes| bytes == text.as_bytes())
            .unwrap();
        for offset in start..start + text.len() {
            assert_eq!(map.point(offset), screen.point(0, 3));
        }
        assert_eq!(map.point(0), screen.point(0, 0));
        assert_eq!(map.point(bytes.len() - 1), screen.point(1, 0));
        formatter.content = Content::None;
        let (bytes, map) = formatter.format_with_map().unwrap();
        assert_eq!(bytes.len(), map.len());
        assert!((0..map.len()).all(|offset| map.point(offset) == screen.point(0, 0)));
        formatter.extra = TerminalExtra::NONE;
        let (bytes, map) = formatter.format_with_map().unwrap();
        assert!(bytes.is_empty());
        assert!(map.is_empty());
    }
}

#[test]
fn byte_maps_keep_native_blank_line_coordinates_without_resolving_invalid_cells() {
    let mut terminal = Terminal::new(1024, 3, 100);
    terminal.feed(b"first\r\n");
    terminal.feed(&b"\r\n".repeat(80));
    terminal.feed(b"last");
    let screen = terminal.screen();
    let formatter = screen.formatter(Format::Plain);
    let (bytes, map) = formatter.format_with_map().unwrap();
    assert_eq!(bytes, formatter.format().unwrap());
    assert_eq!(bytes.len(), map.len());
    // Blank rows carried from the preceding page are attributed to the next
    // page, even when their coordinates exceed that page's physical height.
    let last_newline = bytes.iter().rposition(|&byte| byte == b'\n').unwrap();
    let position = map.get(last_newline).unwrap();
    assert_eq!((position.page, position.x, position.y), (1, 0, 80));
    assert!(map.point(last_newline).is_none());
    assert_eq!(
        map.point(bytes.len() - 1),
        screen.point(screen.history_len() + 2, 3)
    );
}

#[test]
fn formatter_options_borrow_colors_and_replace_text_without_changing_the_source() {
    let mut terminal = Terminal::new(8, 2, 100);
    terminal.feed(b"\x1b[31;44;58;5;2ma b");
    let before = rustty_vt::snapshot::encode_to_vec(&terminal).unwrap();
    let mut palette: [[u8; 3]; 256] = rustty_vt::default_palette().try_into().unwrap();
    palette[1] = [1, 2, 3];
    palette[2] = [4, 5, 6];
    palette[4] = [7, 8, 9];
    let maps = [
        CodepointMap {
            range: ['a', 'z'],
            replacement: Replacement::Codepoint('X'),
        },
        CodepointMap {
            range: ['b', 'b'],
            replacement: Replacement::String("<&é"),
        },
    ];
    let mut formatter = terminal.screen().formatter(Format::Html);
    formatter.options.foreground = Some([10, 11, 12]);
    formatter.options.background = Some([13, 14, 15]);
    formatter.options.palette = Some(&palette);
    formatter.options.codepoint_map = &maps;
    assert_eq!(formatter.format().unwrap(), b"<div style=\"font-family: monospace; white-space: pre;background-color: #0d0e0f;color: #0a0b0c;\"><div style=\"display: inline;color: rgb(1, 2, 3);background-color: rgb(7, 8, 9);text-decoration-color: rgb(4, 5, 6);\">X &lt;&amp;&#233;</div></div>");
    formatter.options.emit = Format::Plain;
    assert_eq!(formatter.format().unwrap(), "X <&é".as_bytes());
    assert_eq!(
        rustty_vt::snapshot::encode_to_vec(&terminal).unwrap(),
        before
    );
}

#[test]
fn full_vt_export_restores_pending_wrap_before_the_active_cursor_attributes() {
    let mut terminal = Terminal::new(4, 3, 100);
    terminal
        .feed(b"\x1b[31mabcd\x1b[32m\x1b]8;id=current;https://example.org\x07\x1b[1\"q\x1b[=21;1u");
    let before = rustty_vt::snapshot::encode_to_vec(&terminal).unwrap();
    let mut formatter = terminal.formatter(Format::Vt);
    formatter.extra = TerminalExtra::ALL;
    let output = formatter.format().unwrap();
    assert_eq!(
        rustty_vt::snapshot::encode_to_vec(&terminal).unwrap(),
        before
    );

    let mut replayed = Terminal::new(4, 3, 100);
    replayed.feed(&output);
    assert!(replayed.screen().cursor.pending_wrap);
    assert_eq!(replayed.screen().cursor, terminal.screen().cursor);
    assert_eq!(replayed.screen().kitty_keyboard.current(), 21);
    terminal.feed(b"e");
    replayed.feed(b"e");
    assert_eq!(
        serde_json::to_value(replayed.screen()).unwrap()["rows"],
        serde_json::to_value(terminal.screen()).unwrap()["rows"],
    );
    assert_eq!(replayed.screen().cursor, terminal.screen().cursor);
}

#[test]
fn terminal_export_replays_pending_wrap_at_restored_horizontal_margins() {
    for stream in [
        "\x1b[?69h\x1b[;2s00",
        "\x1b[?69h\x1b[3;6s\x1b[1;5H😀",
        "\x1b[?69h\x1b[3;6s\x1b[1;20Hx",
    ] {
        let mut source = Terminal::new(20, 4, 0);
        source.feed(stream.as_bytes());
        assert!(source.screen().cursor.pending_wrap);
        let mut formatter = source.formatter(Format::Vt);
        formatter.extra = TerminalExtra::ALL;
        let mut replayed = Terminal::new(20, 4, 0);
        replayed.feed(&formatter.format().unwrap());
        assert_eq!(
            source.screen().cursor,
            replayed.screen().cursor,
            "{stream:?}"
        );
        source.feed(b"X");
        replayed.feed(b"X");
        let lines = |t: &Terminal| {
            t.screen()
                .rows()
                .map(|row| t.screen().row_text(row))
                .collect::<Vec<_>>()
        };
        assert_eq!(lines(&source), lines(&replayed), "{stream:?}");
        assert_eq!(source.screen().cursor, replayed.screen().cursor);
    }
}

#[test]
fn export_without_restored_margins_does_not_reprint_the_margin_cell() {
    let mut source = Terminal::new(20, 4, 0);
    source.feed(b"\x1b[?69h\x1b[;2s00");
    for (modes, scrolling_region) in [(false, false), (false, true), (true, false)] {
        let mut formatter = source.formatter(Format::Vt);
        formatter.extra = TerminalExtra {
            modes,
            scrolling_region,
            ..TerminalExtra::ALL
        };
        let mut replayed = Terminal::new(20, 4, 0);
        replayed.feed(&formatter.format().unwrap());
        assert!(!replayed.screen().cursor.pending_wrap);
        assert_eq!(replayed.screen().cursor.col, 1);
    }
    let mut formatter = source.screen().formatter(Format::Vt);
    formatter.extra = rustty_vt::formatter::ScreenExtra::ALL;
    let mut replayed = Terminal::new(20, 4, 0);
    replayed.feed(&formatter.format().unwrap());
    assert!(!replayed.screen().cursor.pending_wrap);
    assert_eq!(replayed.screen().cursor.col, 1);
}

#[test]
fn state_only_vt_export_restores_terminal_settings_without_printing_content() {
    let mut terminal = Terminal::new(8, 4, 100);
    terminal.feed(b"text\x1b[?1h\x1b[?7l\x1b[?69h\x1b[2;7s\x1b[2;3r\x1b[3g\x1b[2G\x1bH\x1b[6G\x1bH\x1b[>4;2m\x1b]7;file://host/\xffpath\x07\x1b[2;4H");
    let mut formatter = terminal.formatter(Format::Vt);
    formatter.content = Content::None;
    formatter.extra = TerminalExtra::ALL;
    let mut replayed = Terminal::new(8, 4, 100);
    replayed.feed(&formatter.format().unwrap());
    assert!(
        replayed
            .screen()
            .rows()
            .all(|row| replayed.screen().row_text(row).is_empty())
    );
    assert_eq!(replayed.screen().cursor, terminal.screen().cursor);
    for mode in [1, 7, 69] {
        assert_eq!(replayed.modes.dec(mode), terminal.modes.dec(mode));
    }
    assert_eq!(replayed.tabstops(), terminal.tabstops());
    assert!(replayed.modify_other_keys);
    assert_eq!(
        replayed.working_directory_bytes(),
        terminal.working_directory_bytes()
    );
    assert_eq!(
        (
            replayed.margins.top,
            replayed.margins.bottom,
            replayed.margins.left,
            replayed.margins.right
        ),
        (
            terminal.margins.top,
            terminal.margins.bottom,
            terminal.margins.left,
            terminal.margins.right
        )
    );
}

#[test]
fn full_vt_export_preserves_cell_links_and_restores_the_active_cursor_link() {
    let mut terminal = Terminal::new(20, 3, 100);
    terminal.feed(b"\x1b]8;;https://a.example\x1b\\aa\x1b]8;;\x1b\\ ");
    terminal.feed(b"\x1b]8;id=raw;https://b.example/\xff\x1b\\bb\x1b[9Gcc\x1b]8;;\x1b\\\r\n");
    terminal.feed(
        "\x1b]8;id=styled;https://c.example\x1b\\\x1b[1mé界\x1b[0m\x1b]8;;\x1b\\ plain".as_bytes(),
    );
    terminal.feed(b"\x1b]8;id=current;https://cursor.example\x1b\\");
    let before = rustty_vt::snapshot::encode_to_vec(&terminal).unwrap();
    let mut formatter = terminal.formatter(Format::Vt);
    formatter.extra = TerminalExtra::ALL;
    let output = formatter.format().unwrap();
    assert_eq!(
        rustty_vt::snapshot::encode_to_vec(&terminal).unwrap(),
        before
    );

    let mut replayed = Terminal::new(20, 3, 100);
    replayed.feed(&output);
    for (source, target) in terminal.screen().rows().zip(replayed.screen().rows()) {
        for col in 0..source.cells.len() {
            assert_eq!(source.hyperlink(col), target.hyperlink(col), "column {col}");
        }
    }
    assert_eq!(terminal.screen().cursor, replayed.screen().cursor);
    terminal.feed(b"!");
    replayed.feed(b"!");
    assert_eq!(
        terminal.screen().row(1).hyperlink(9),
        replayed.screen().row(1).hyperlink(9)
    );
}

#[test]
fn vt_hyperlink_transitions_preserve_ids_and_map_escapes_to_the_linked_cells() {
    let open_a = b"\x1b]8;id=a;https://example.org\x1b\\";
    let open_b = b"\x1b]8;id=b;https://example.org\x1b\\";
    let close = b"\x1b]8;;\x1b\\";
    let input = [open_a.as_slice(), b"ab", open_b, b"cd", close].concat();
    let mut terminal = Terminal::new(8, 2, 0);
    terminal.feed(&input);
    let screen = terminal.screen();
    let (bytes, map) = screen.formatter(Format::Vt).format_with_map().unwrap();
    assert_eq!(bytes, input);
    let expected = [
        vec![0; open_a.len() + 1],
        vec![1],
        vec![2; open_b.len() + 1],
        vec![3; 1 + close.len()],
    ]
    .concat();
    assert_eq!(bytes.len(), map.len());
    for (offset, col) in expected.into_iter().enumerate() {
        assert_eq!(map.point(offset), screen.point(0, col));
    }
    let selection = Selection {
        start: screen.point(0, 1).unwrap(),
        end: screen.point(0, 2).unwrap(),
        rectangular: false,
    };
    assert_eq!(
        screen
            .format_selection(selection, Options::new(Format::Vt))
            .unwrap(),
        [open_a.as_slice(), b"b", open_b, b"c", close].concat(),
    );
}

#[test]
fn vt_hyperlinks_span_skipped_cells_and_follow_hard_and_soft_wraps() {
    let open = "\x1b]8;;https://example.org\x1b\\";
    let close = "\x1b]8;;\x1b\\";
    for (columns, unwrap, body, expected) in [
        (
            8,
            false,
            "ab\x1b[5Gcd".to_owned(),
            format!("{open}ab\x1b[2Ccd{close}"),
        ),
        (
            8,
            false,
            format!("ab{close}\r\ncd"),
            format!("{open}ab\r\n{close}cd"),
        ),
        (
            8,
            false,
            "ab\r\ncd".to_owned(),
            format!("{open}ab\r\ncd{close}"),
        ),
        (
            4,
            false,
            "abcdef".to_owned(),
            format!("{open}abcd\r\nef{close}"),
        ),
        (4, true, "abcdef".to_owned(), format!("{open}abcdef{close}")),
        (
            4,
            true,
            "ab\x1b[4Gde".to_owned(),
            format!("{open}ab\x1b[1Cde{close}"),
        ),
    ] {
        let mut terminal = Terminal::new(columns, 3, 0);
        terminal.feed(format!("{open}{body}{close}").as_bytes());
        let mut formatter = terminal.screen().formatter(Format::Vt);
        formatter.options.unwrap = unwrap;
        let (output, map) = formatter.format_with_map().unwrap();
        assert_eq!(output, expected.as_bytes(), "{body:?}, unwrap={unwrap}");
        assert_eq!(output.len(), map.len());
        let mut replayed = Terminal::new(columns, 3, 0);
        replayed.feed(&output);
        assert!(replayed.screen().cursor.hyperlink.is_none());
        for (source, target) in terminal.screen().rows().zip(replayed.screen().rows()) {
            for col in 0..source.cells.len() {
                assert_eq!(
                    source.hyperlink(col).map(|link| link.uri_bytes()),
                    target.hyperlink(col).map(|link| link.uri_bytes()),
                    "{body:?}, column {col}",
                );
            }
        }
    }
}

#[test]
fn vt_replay_preserves_null_cells_and_erased_backgrounds() {
    let mut terminal = Terminal::new(20, 4, 0);
    terminal.feed(
        b"\x1b[41mred\x1b[0m\x1b[10Gplain\r\n\
          \x1b[44m\x1b[K\x1b[0m\r\n\
          CPU:\x1b[42m\x1b[K\x1b[48;2;1;2;3m\x1b[15G\x1b[3X\x1b[0m\x1b[19Gx\r\n\
            spaces  \x1b[1mbold\x1b[0m",
    );
    let screen = terminal.screen();
    let (output, map) = screen.formatter(Format::Vt).format_with_map().unwrap();
    assert_eq!(output.len(), map.len());
    let mut restored = Terminal::new(20, 4, 0);
    restored.feed(&output);
    for (source, target) in screen.rows().zip(restored.screen().rows()) {
        for col in 0..source.cells.len() {
            assert_eq!(source.cells[col].codepoint(), target.cells[col].codepoint());
            assert_eq!(
                source.cells[col].background(),
                target.cells[col].background()
            );
            assert_eq!(source.style(col), target.style(col));
        }
    }
}

#[test]
fn vt_blank_steps_and_background_runs_map_to_the_first_cell() {
    for (input, sequence, column) in [
        (b"\x1b[4GX".as_slice(), b"\x1b[3C".as_slice(), 0),
        (b"\x1b[41mred\x1b[0m\x1b[10GX", b"\x1b[6C", 3),
        (b"CPU:\x1b[41m\x1b[K", b"\x1b[16X\x1b[16C", 4),
    ] {
        let mut terminal = Terminal::new(20, 2, 0);
        terminal.feed(input);
        let screen = terminal.screen();
        let (output, map) = screen.formatter(Format::Vt).format_with_map().unwrap();
        let start = output
            .windows(sequence.len())
            .position(|bytes| bytes == sequence)
            .unwrap();
        assert_eq!(output.len(), map.len());
        for offset in start..start + sequence.len() {
            assert_eq!(map.point(offset), screen.point(0, column));
        }
    }
}

#[test]
fn vt_unwrap_writes_carried_blanks_without_previous_style_or_hyperlink() {
    let mut terminal = Terminal::new(10, 3, 0);
    terminal.feed(
        "\x1b]8;;https://example.org\x1b\\\x1b[41mabc\x1b[0m\x1b[10G中\x1b]8;;\x1b\\".as_bytes(),
    );
    let mut formatter = terminal.screen().formatter(Format::Vt);
    formatter.options.unwrap = true;
    assert_eq!(
        formatter.format().unwrap(),
        "\x1b[0m\x1b[48;5;1m\x1b]8;;https://example.org\x1b\\abc\x1b[0m\x1b]8;;\x1b\\      \x1b]8;;https://example.org\x1b\\中\x1b]8;;\x1b\\".as_bytes(),
    );
}

#[test]
fn untrimmed_vt_keeps_trailing_blank_rows_and_maps_each_newline() {
    let mut terminal = Terminal::new(10, 6, 0);
    terminal.feed(b"one\r\ntwo");
    let screen = terminal.screen();
    let mut formatter = screen.formatter(Format::Vt);
    formatter.options.trim = false;
    let (output, map) = formatter.format_with_map().unwrap();
    assert_eq!(output, b"one\r\ntwo\r\n\r\n\r\n\r\n");
    assert_eq!(output.len(), map.len());
    for index in 0..4 {
        let point = screen.point(1 + index, if index == 0 { 2 } else { 0 });
        assert_eq!(map.point(8 + index * 2), point);
        assert_eq!(map.point(9 + index * 2), point);
    }
    formatter.content = Content::Selection(Selection {
        start: screen.point(1, 0).unwrap(),
        end: screen.point(3, 5).unwrap(),
        rectangular: false,
    });
    assert_eq!(formatter.format().unwrap(), b"two\r\n\r\n");
    formatter.options.trim = true;
    assert_eq!(formatter.format().unwrap(), b"two");
    formatter.content = Content::All;
    formatter.options.emit = Format::Plain;
    formatter.options.trim = false;
    assert_eq!(formatter.format().unwrap(), b"one\ntwo");
}

#[test]
fn untrimmed_vt_keeps_empty_screens_and_blank_tails_across_pages() {
    let blank = Terminal::new(10, 4, 0);
    let mut formatter = blank.screen().formatter(Format::Vt);
    formatter.options.trim = false;
    let (output, map) = formatter.format_with_map().unwrap();
    assert_eq!(output, b"\r\n\r\n\r\n");
    assert_eq!(map.len(), output.len());
    for index in 0..3 {
        assert_eq!(map.point(index * 2), blank.screen().point(index, 0));
    }

    let mut terminal = Terminal::new(1024, 3, 100);
    terminal.feed(&b"x\r\n".repeat(80));
    terminal.feed(b"\r\n\r\n");
    let screen = terminal.screen();
    assert!(screen.page_allocations().count() > 1);
    let mut formatter = screen.formatter(Format::Vt);
    formatter.options.trim = false;
    let (output, map) = formatter.format_with_map().unwrap();
    assert_eq!(output, [&b"x\r\n".repeat(80)[..], b"\r\n\r\n"].concat());
    assert_eq!(map.len(), output.len());
    assert_eq!(map.point(output.len() - 1), screen.point(81, 0));
    let mut restored = Terminal::new(1024, 3, 100);
    restored.feed(&output);
    assert_eq!(restored.screen().history_len(), screen.history_len());
    for (source, target) in screen.all_rows().zip(restored.screen().all_rows()) {
        assert_eq!(screen.row_text(source), restored.screen().row_text(target));
    }
}

#[test]
fn vt_hyperlinks_survive_physical_page_boundaries_without_leaking() {
    let mut terminal = Terminal::new(1024, 3, 100);
    terminal.feed(b"\x1b]8;id=history;https://example.org\x1b\\");
    terminal.feed(&b"x\r\n".repeat(80));
    terminal.feed(b"y\x1b]8;;\x1b\\\r\nplain");
    let screen = terminal.screen();
    let (output, map) = screen.formatter(Format::Vt).format_with_map().unwrap();
    assert!(map.get(output.len() - 1).unwrap().page > 0);
    assert_eq!(output.len(), map.len());
    let mut replayed = Terminal::new(1024, 3, 100);
    replayed.feed(&output);
    assert!(replayed.screen().cursor.hyperlink.is_none());
    let original_rows: Vec<_> = screen.all_rows().collect();
    let replayed_rows: Vec<_> = replayed.screen().all_rows().collect();
    assert_eq!(original_rows.len(), replayed_rows.len());
    for (source, target) in original_rows.into_iter().zip(replayed_rows) {
        assert_eq!(source.hyperlink(0), target.hyperlink(0));
        assert!(target.hyperlink(1).is_none());
    }
}

#[test]
fn html_and_plain_hyperlink_exports_keep_their_existing_formats() {
    let mut terminal = Terminal::new(16, 2, 0);
    terminal.feed(b"\x1b]8;id=a;https://example.org?a=1&b=2\x1b\\link\x1b]8;;\x1b\\ normal");
    let screen = terminal.screen();
    assert_eq!(
        screen.formatter(Format::Plain).format().unwrap(),
        b"link normal"
    );
    let (html, map) = screen.formatter(Format::Html).format_with_map().unwrap();
    assert_eq!(html, b"<div style=\"font-family: monospace; white-space: pre;\"><a href=\"https://example.org?a=1&amp;b=2\">link</a> normal</div>");
    assert_eq!(html.len(), map.len());
    let closing = html.windows(4).position(|bytes| bytes == b"</a>").unwrap();
    for offset in closing..closing + 4 {
        assert_eq!(map.point(offset), screen.point(0, 3));
    }
}

#[test]
fn html_hyperlink_export_allows_expected_schemes_and_escapes_uri_bytes() {
    for (uri, href) in [
        (
            b"HTTPS://example.org/caf\xc3\xa9 a\xff\x7f?x=\"1\"&y=<2>".as_slice(),
            "HTTPS://example.org/caf%C3%A9%20a%FF%7F?x=&quot;1&quot;&amp;y=&lt;2&gt;",
        ),
        (b"http://example.org", "http://example.org"),
        (b"mailto:user@example.org", "mailto:user@example.org"),
        (b"file://host/path", "file://host/path"),
        (b"x-custom://example.org", "#"),
        (b"javascript:", "#"),
        (b" https://example.org", "#"),
        (b"//example.org", "#"),
    ] {
        let mut terminal = Terminal::new(16, 2, 0);
        let open = [b"\x1b]8;;".as_slice(), uri, b"\x1b\\"].concat();
        terminal.feed(&open);
        terminal.feed(b"link\x1b]8;;\x1b\\ normal");
        let screen = terminal.screen();
        let (html, map) = screen.formatter(Format::Html).format_with_map().unwrap();
        let expected = format!(
            "<div style=\"font-family: monospace; white-space: pre;\"><a href=\"{href}\">link</a> normal</div>"
        );
        assert_eq!(html, expected.as_bytes());
        assert_eq!(map.len(), html.len());
        let vt = screen.formatter(Format::Vt).format().unwrap();
        assert!(vt.starts_with(&open));
    }
}

#[test]
fn terminal_cursor_export_retains_application_shape_and_blink() {
    use rustty_vt::formatter::{Format, TerminalExtra};
    for style in 1..=6 {
        for blink in [false, true] {
            let mut source = Terminal::new(10, 2, 10);
            source.feed(
                format!("\x1b[{style} q\x1b[?12{}", if blink { 'h' } else { 'l' }).as_bytes(),
            );
            let mut formatter = source.formatter(Format::Vt);
            formatter.extra = TerminalExtra::ALL;
            let mut restored = Terminal::new(10, 2, 10);
            restored.feed(&formatter.format().unwrap());
            assert_eq!(restored.screen().cursor.shape, source.screen().cursor.shape);
            assert_eq!(restored.screen().cursor.blink, blink);
        }
    }
    let mut source = Terminal::new(10, 2, 10);
    source.set_default_cursor(rustty_vt::CursorShape::Bar, None);
    let mut formatter = source.formatter(Format::Vt);
    formatter.extra = TerminalExtra::ALL;
    let mut restored = Terminal::new(10, 2, 10);
    restored.feed(&formatter.format().unwrap());
    restored.set_default_cursor(rustty_vt::CursorShape::Underline, None);
    assert_eq!(
        restored.screen().cursor.shape,
        rustty_vt::CursorShape::Underline
    );
}
