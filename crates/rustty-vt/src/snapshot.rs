//! GHOSTSNP version 1 terminal persistence.
//!
//! The encoder streams active rows before history. Decode budgets bound record
//! sizes and the total cells restored. Native PAGE capacities bound style
//! admission, grapheme suffix storage and live hyperlink string ownership.
//! Unknown optional records are skipped after validating their size and CRC.
//! Kitty images and placements use optional records; selection is not persisted.
//! Physical PAGE widths are preserved on restore and during in-bounds edits.
//! Column resizes reflow them; edits beyond a narrow row extend it safely.
use crate::graphics::snapshot as kitty;
use crate::modes::Modes;
use crate::packed::{Cell, RowHeader};
use crate::page_capacity_serde::{hyperlink_capacity_hint, hyperlink_cells_from_hint};
use crate::page_layout::PageCapacity;
use crate::page_list::{Page, PageList};
use crate::page_resources::{
    GraphemeAdmission, Hyperlink as Link, HyperlinkAdmission, HyperlinkFull, StyleAdmission,
};
use crate::screen::{Charset, CharsetState, KittyKeyboard, SavedCursor};
use crate::{
    Color, Cursor, CursorShape, HyperlinkData, HyperlinkId, Margins, Row, Screen, ScrollbackLimits,
    SemanticContent, Style, Terminal, Underline, default_palette,
};
use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::sync::Arc;

const MAGIC: &[u8; 10] = b"GHOSTSNP\x01\x00";
// Rustty extension; older readers skip this record and use the legacy header.
const POINTER_SHAPES: u16 = 0x8001;
const SAVED_MOUSE: u16 = 0x8002;
const ATTRIBUTE_EXTENT: u16 = 0x8003;
const PROGRAM_STATUS: u16 = 0x8004;
const TEXT_SPANS: u16 = 0x8007;
const EXTRA_CURSORS: u16 = 0x8008;
const PANE_DETAILS: u16 = 0x8009;
const TEXT_SPAN_CHUNK_BYTES: usize = 1024 * 1024;
// Covers 256 maximum-length reports even with JSON string escaping.
const MAX_PROGRAM_STATUS_BYTES: usize = 2 * 1024 * 1024;
const MAX_PANE_DETAILS_BYTES: usize = 1024 * 1024;

pub(crate) fn invalid(message: impl Into<Box<dyn std::error::Error + Send + Sync>>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub(crate) fn u16_bytes(out: &mut Vec<u8>, value: usize) -> io::Result<()> {
    out.extend_from_slice(
        &u16::try_from(value)
            .map_err(|_| invalid("snapshot u16 overflow"))?
            .to_le_bytes(),
    );
    Ok(())
}
pub(crate) fn u32_bytes(out: &mut Vec<u8>, value: usize) -> io::Result<()> {
    out.extend_from_slice(
        &u32::try_from(value)
            .map_err(|_| invalid("snapshot u32 overflow"))?
            .to_le_bytes(),
    );
    Ok(())
}
fn bytes_string(out: &mut Vec<u8>, value: &[u8]) -> io::Result<()> {
    u32_bytes(out, value.len())?;
    out.extend_from_slice(value);
    Ok(())
}
pub(crate) fn record(out: &mut impl Write, tag: u16, payload: &[u8]) -> io::Result<()> {
    record_parts(out, tag, &[payload])
}
pub(crate) fn record_parts(out: &mut impl Write, tag: u16, parts: &[&[u8]]) -> io::Result<()> {
    let mut header = [0u8; 10];
    header[..2].copy_from_slice(&tag.to_le_bytes());
    let length = parts
        .iter()
        .try_fold(0usize, |length, part| length.checked_add(part.len()))
        .and_then(|length| u32::try_from(length).ok())
        .ok_or_else(|| invalid("snapshot record overflow"))?;
    header[2..6].copy_from_slice(&length.to_le_bytes());
    let crc = parts
        .iter()
        .fold(crc32c::crc32c(&header[..6]), |crc, part| {
            crc32c::crc32c_append(crc, part)
        });
    header[6..].copy_from_slice(&crc.to_le_bytes());
    out.write_all(&header)?;
    for part in parts {
        out.write_all(part)?;
    }
    Ok(())
}
fn optional_bool(value: Option<bool>) -> u8 {
    value.map_or(0, |b| 1 + u8::from(b))
}
fn semantic(value: SemanticContent) -> u8 {
    match value {
        SemanticContent::Output => 0,
        SemanticContent::Input => 1,
        SemanticContent::Prompt => 2,
    }
}
pub(crate) fn cursor_shape(shape: CursorShape) -> u8 {
    match shape {
        CursorShape::Bar => 0,
        CursorShape::Block => 1,
        CursorShape::Underline => 2,
        CursorShape::HollowBlock => 3,
    }
}
fn charset(state: &CharsetState) -> u16 {
    let mut bits = 0;
    for (i, set) in state.slots.iter().enumerate() {
        let v: u16 = match set {
            Charset::Utf8 => 0,
            Charset::Ascii => 1,
            Charset::British => 2,
            Charset::DecSpecial => 3,
        };
        bits |= v << (2 * i);
    }
    bits | ((state.gl as u16) << 8)
        | ((state.gr as u16) << 10)
        | ((state.single.map_or(0, |v| v + 1) as u16) << 12)
}
fn color(out: &mut Vec<u8>, value: Color) {
    out.extend_from_slice(&match value {
        Color::Default => [0, 0, 0, 0],
        Color::Indexed(i) => [1, i, 0, 0],
        Color::Rgb(r, g, b) => [2, r, g, b],
    });
}
fn style(out: &mut Vec<u8>, value: Style) {
    color(out, value.foreground);
    color(out, value.background);
    color(out, value.underline_color);
    let flags = [
        value.bold,
        value.italic,
        value.faint,
        value.blink,
        value.inverse,
        value.invisible,
        value.strikethrough,
        value.overline,
    ]
    .iter()
    .enumerate()
    .fold(0u16, |flags, (i, &v)| flags | (u16::from(v) << i));
    let underline: u16 = match value.underline {
        Underline::None => 0,
        Underline::Single => 1,
        Underline::Double => 2,
        Underline::Curly => 3,
        Underline::Dotted => 4,
        Underline::Dashed => 5,
    };
    out.extend_from_slice(&(flags | (underline << 8)).to_le_bytes());
    out.extend_from_slice(&[0, 0]);
}

impl Link {
    fn validate(&self) -> io::Result<()> {
        if self.uri.is_empty() {
            return Err(invalid("empty snapshot hyperlink URI"));
        }
        if matches!(&self.id, HyperlinkId::Explicit(id) if id.is_empty()) {
            return Err(invalid("empty snapshot hyperlink ID"));
        }
        Ok(())
    }
    fn encode(&self, out: &mut Vec<u8>) -> io::Result<()> {
        self.validate()?;
        match &self.id {
            HyperlinkId::Implicit(id) => {
                out.push(1);
                out.extend_from_slice(&id.to_le_bytes());
            }
            HyperlinkId::Explicit(id) => {
                out.push(2);
                bytes_string(out, id)?;
            }
        }
        bytes_string(out, &self.uri)
    }
}

fn encode_terminal(t: &Terminal) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    u16_bytes(&mut out, t.cols.into())?;
    u16_bytes(&mut out, t.rows.into())?;
    out.extend_from_slice(&t.width_px.to_le_bytes());
    out.extend_from_slice(&t.height_px.to_le_bytes());
    for value in [
        t.margins.top,
        t.margins.bottom,
        t.margins.left,
        t.margins.right,
    ] {
        u16_bytes(&mut out, value)?;
    }
    out.push(u8::from(t.status_display));
    u16_bytes(&mut out, usize::from(t.alternate_active))?;
    u16_bytes(&mut out, 1 + usize::from(t.alternate.is_some()))?;
    out.extend_from_slice(&t.previous_char.map_or(u32::MAX, u32::from).to_le_bytes());
    let m = &t.metadata;
    out.extend_from_slice(&[
        u8::from(m.cursor_is_default),
        m.cursor_default_shape,
        optional_bool(m.cursor_default_blink),
        m.shell_redraw,
        u8::from(t.modify_other_keys),
    ]);
    out.push(match t.mouse_mode {
        9 => 1,
        1000 => 2,
        1002 => 3,
        1003 => 4,
        _ => 0,
    });
    out.push(match t.mouse_format {
        1005 => 1,
        1006 => 2,
        1015 => 3,
        1016 => 4,
        _ => 0,
    });
    out.extend_from_slice(&[
        optional_bool(m.mouse_shift_capture),
        t.screen().pointer_shapes.current().unwrap_or(8),
        u8::from(m.password_input),
    ]);
    for bits in t.modes.packed() {
        out.extend_from_slice(&bits.to_le_bytes());
    }
    for (i, current) in [Some(t.background), Some(t.foreground), t.cursor_color]
        .into_iter()
        .enumerate()
    {
        let [default, mut overridden] = m.colors[i];
        let fallback = match i {
            0 => Some([0; 3]),
            1 => Some([255; 3]),
            _ => None,
        };
        if !(i < 2 && t.tmux_pane_style.is_some()) && overridden.or(default).or(fallback) != current
        {
            overridden = current;
        }
        for value in [default, overridden] {
            out.push(u8::from(value.is_some()));
            out.extend_from_slice(&value.unwrap_or([0; 3]));
        }
    }
    for value in [t.limits().bytes, t.limits().lines] {
        out.extend_from_slice(&value.map_or(u64::MAX, |v| v as u64).to_le_bytes());
    }
    debug_assert_eq!(out.len(), 103);
    for chunk in t.tabstops.chunks(8) {
        out.push(
            chunk
                .iter()
                .enumerate()
                .fold(0u8, |bits, (i, &v)| bits | (u8::from(v) << i)),
        );
    }
    if m.original_palette.len() != 256 || t.palette.len() != 256 {
        return Err(invalid("snapshot palette must have 256 colors"));
    }
    for rgb in &m.original_palette {
        out.extend_from_slice(rgb);
    }
    let mut mask = m.palette_overrides;
    for i in 0..256 {
        if t.palette[i] != m.original_palette[i] {
            mask[i / 8] |= 1 << (i % 8);
        }
    }
    out.extend_from_slice(&mask);
    for i in 0..256 {
        if mask[i / 8] & (1 << (i % 8)) != 0 {
            out.extend_from_slice(&t.palette[i]);
        }
    }
    for (raw, text) in [(&m.pwd_raw, &t.working_directory), (&m.title_raw, &t.title)] {
        let bytes = raw
            .as_ref()
            .filter(|bytes| String::from_utf8_lossy(bytes) == *text)
            .map_or(text.as_bytes(), |bytes| bytes.as_slice());
        bytes_string(&mut out, bytes)?;
    }
    Ok(out)
}

fn encode_screen(screen: &Screen, key: usize, page_count: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    u16_bytes(&mut out, key)?;
    u16_bytes(&mut out, page_count)?;
    out.extend_from_slice(&(screen.history_len() as u64).to_le_bytes());
    let c = &screen.cursor;
    u16_bytes(&mut out, c.col)?;
    u16_bytes(&mut out, c.row)?;
    let m = &screen.metadata;
    out.push(cursor_shape(c.shape));
    out.push(
        u8::from(c.pending_wrap)
            | (u8::from(c.protected) << 1)
            | (semantic(c.semantic) << 2)
            | (u8::from(m.cursor_clear_eol) << 4),
    );
    style(&mut out, c.style);
    out.extend_from_slice(&m.hyperlink_implicit_id.to_le_bytes());
    out.extend_from_slice(&charset(&screen.charset).to_le_bytes());
    out.push(if screen.iso_protection {
        1
    } else {
        m.protected_mode
    });
    out.push(screen.kitty_keyboard.index);
    out.extend_from_slice(&screen.kitty_keyboard.flags);
    out.extend_from_slice(&m.semantic_click);
    out.push(u8::from(screen.saved_cursor.is_some()));
    debug_assert_eq!(out.len(), 53);
    if let Some(saved) = &screen.saved_cursor {
        u16_bytes(&mut out, saved.cursor.col)?;
        u16_bytes(&mut out, saved.cursor.row)?;
        style(&mut out, saved.cursor.style);
        out.push(
            u8::from(saved.cursor.protected)
                | (u8::from(saved.cursor.pending_wrap) << 1)
                | (u8::from(saved.origin) << 2),
        );
        out.extend_from_slice(&charset(&saved.charset).to_le_bytes());
    }
    if let Some(link) = Link::from_cursor(c) {
        link.encode(&mut out)?;
    } else {
        out.push(0);
    }
    Ok(out)
}

fn encoding_capacity(
    mut capacity: PageCapacity,
    styles: Option<&[Style]>,
    links: Option<&[Link]>,
    linked_cells: usize,
    suffixes: &[(usize, usize, Vec<u32>)],
) -> io::Result<PageCapacity> {
    fn grow(value: u32, maximum: u32) -> io::Result<u32> {
        if value == maximum {
            return Err(invalid("snapshot resources exceed native page capacity"));
        }
        Ok(value.saturating_mul(2).max(1).min(maximum))
    }

    if suffixes.iter().any(|(_, _, cps)| cps.len() > 64) {
        return Err(invalid("snapshot grapheme exceeds the native suffix limit"));
    }
    for link in links.unwrap_or_default() {
        link.validate()?;
    }
    // Public detached cell values need sufficient admission hints. Owned
    // style/link tables already carry the native capacity and insertion IDs.
    loop {
        let layout = capacity
            .layout()
            .map_err(|_| invalid("invalid snapshot encoding capacity"))?;
        let mut changed = false;
        let mut style_set = StyleAdmission::new(layout.styles_layout);
        if styles.is_some_and(|styles| !styles.iter().all(|&style| style_set.admit(style))) {
            capacity.styles = grow(u32::from(capacity.styles), u32::from(u16::MAX))? as u16;
            changed = true;
        }
        let limit = layout.hyperlink_map_layout.capacity as usize * 80 / 100;
        if linked_cells > limit {
            capacity.hyperlink_cells =
                grow(u32::from(capacity.hyperlink_cells), u32::from(u16::MAX))? as u16;
            changed = true;
        }
        if let Some(links) = links {
            let mut admission = HyperlinkAdmission::new(
                layout.hyperlink_set_layout,
                layout.string_alloc_layout,
                limit,
            );
            let result = links
                .iter()
                .try_for_each(|link| admission.decode(link, true).map(|_| ()));
            if matches!(result, Err(HyperlinkFull::Set(_))) {
                capacity.hyperlink_bytes =
                    grow(u32::from(capacity.hyperlink_bytes), u32::from(u16::MAX))? as u16;
                changed = true;
            }
            if matches!(result, Err(HyperlinkFull::Strings)) {
                capacity.string_bytes = grow(capacity.string_bytes, u32::MAX)?;
                changed = true;
            }
        }
        let mut graphemes = GraphemeAdmission::new(
            layout.grapheme_alloc_layout,
            layout.grapheme_map_layout.capacity as usize,
        );
        if !suffixes
            .iter()
            .all(|(_, _, cps)| graphemes.acquire(cps.len() as u8).is_ok())
        {
            capacity.grapheme_bytes = grow(capacity.grapheme_bytes, u32::MAX)?;
            changed = true;
        }
        if !changed {
            return Ok(capacity);
        }
    }
}

fn encode_text_spans(out: &mut impl Write, rows: &[Row<'_>]) -> io::Result<()> {
    if !rows.iter().any(|row| row.has_text_spans) {
        return Ok(());
    }
    let mut data = vec![1, 0];
    for (y, row) in rows.iter().enumerate() {
        if !row.has_text_spans {
            continue;
        }
        for col in 0..row.cells.len() {
            let span = row.cell_span(col);
            if !span.explicit || span.start != col {
                continue;
            }
            let text = row.text(col);
            if !crate::page::valid_span_text(&text) {
                return Err(invalid("invalid text span source"));
            }
            if data.len() + 7 + text.len() > TEXT_SPAN_CHUNK_BYTES {
                record(out, TEXT_SPANS, &data)?;
                data.clear();
                data.extend_from_slice(&[1, 0]);
            }
            u16_bytes(&mut data, y)?;
            u16_bytes(&mut data, col)?;
            data.push(span.width);
            u16_bytes(&mut data, text.len())?;
            data.extend_from_slice(text.as_bytes());
        }
    }
    if data.len() > 2 {
        data[1] = 1;
        record(out, TEXT_SPANS, &data)?;
    }
    Ok(())
}

fn encode_extra_cursor_color(out: &mut Vec<u8>, color: crate::extra_cursors::Color) {
    use crate::extra_cursors::Color;
    out.extend_from_slice(&match color {
        Color::Default => [0, 0, 0, 0],
        Color::Special => [1, 0, 0, 0],
        Color::Rgb(r, g, b) => [2, r, g, b],
        Color::Indexed(index) => [5, index, 0, 0],
    });
}

fn decode_extra_cursor_color(value: [u8; 4]) -> io::Result<crate::extra_cursors::Color> {
    use crate::extra_cursors::Color;
    match value {
        [0, 0, 0, 0] => Ok(Color::Default),
        [1, 0, 0, 0] => Ok(Color::Special),
        [2, r, g, b] => Ok(Color::Rgb(r, g, b)),
        [5, index, 0, 0] => Ok(Color::Indexed(index)),
        _ => Err(invalid("invalid extra cursor color")),
    }
}

fn encode_extra_cursors(out: &mut impl Write, screen: &Screen, key: usize) -> io::Result<()> {
    let state = screen.extra_cursors();
    if state.is_default() {
        return Ok(());
    }
    let mut header = vec![1, key as u8];
    encode_extra_cursor_color(&mut header, state.colors().cursor);
    encode_extra_cursor_color(&mut header, state.colors().text);
    u32_bytes(&mut header, state.shape_bytes().len())?;
    record_parts(out, EXTRA_CURSORS, &[&header, state.shape_bytes()])
}

fn encode_page(rows: &[Row<'_>], page: &Page) -> io::Result<Vec<u8>> {
    let capacity = page.capacity;
    let columns = page.columns;
    if rows
        .iter()
        .any(|row| row.cells.len() != usize::from(columns))
    {
        return Err(invalid(
            "snapshot rows do not match their physical page width",
        ));
    }
    let styles: Vec<_> = page
        .styles
        .iter()
        .map(|(id, value)| (usize::from(id), *value))
        .collect();
    let links: Vec<_> = page
        .links
        .iter()
        .map(|(id, link)| (usize::from(id), link.clone()))
        .collect();
    let mut page_words = Vec::with_capacity(rows.len());
    let mut suffixes = Vec::new();
    let mut linked_cells = 0;
    for (row_index, row) in rows.iter().enumerate() {
        let mut words = Vec::with_capacity(usize::from(columns));
        for (col, cell) in row.cells.iter().enumerate() {
            if cell.has_grapheme() {
                let tail: Vec<_> = row
                    .fallback_text(col)
                    .chars()
                    .skip(1)
                    .map(u32::from)
                    .collect();
                if !tail.is_empty() {
                    suffixes.push((row_index, col, tail));
                }
            }
            let link_id = page.link_id(row.offset + col);
            linked_cells += usize::from(link_id != 0);
            // Version-one wire IDs occupy reserved bits only in this output word.
            words.push(cell.bits() | (u64::from(link_id) << 48));
        }
        page_words.push(words);
    }
    let capacity = encoding_capacity(capacity, None, None, linked_cells, &suffixes)?;
    let mut out = Vec::new();
    u16_bytes(&mut out, usize::from(columns))?;
    u16_bytes(&mut out, rows.len())?;
    u16_bytes(&mut out, styles.len())?;
    u16_bytes(&mut out, links.len())?;
    u16_bytes(&mut out, usize::from(capacity.styles))?;
    u16_bytes(&mut out, usize::from(hyperlink_capacity_hint(capacity)))?;
    u32_bytes(&mut out, capacity.grapheme_bytes as usize)?;
    u32_bytes(&mut out, capacity.string_bytes as usize)?;
    for (id, value) in styles {
        u16_bytes(&mut out, id)?;
        style(&mut out, value);
    }
    for (id, value) in links {
        u16_bytes(&mut out, id)?;
        value.encode(&mut out)?;
    }
    for (row, words) in rows.iter().zip(page_words) {
        let count = words.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
        let word_or = words.iter().fold(0u64, |a, &b| a | b);
        let width = if word_or & !0x3fc == 0 {
            0
        } else if word_or & !0x3fffc == 0 {
            1
        } else if word_or <= u64::from(u32::MAX) {
            2
        } else {
            3
        };
        let row_semantic = match row.semantic {
            SemanticContent::Prompt => 1,
            SemanticContent::Input => 2,
            _ => 0,
        };
        out.push(
            u8::from(row.wrapped)
                | (u8::from(row.wrap_continuation) << 1)
                | (row_semantic << 2)
                | (width << 4),
        );
        u16_bytes(&mut out, count)?;
        for word in words.into_iter().take(count) {
            let word = if width < 2 { word >> 2 } else { word };
            out.extend_from_slice(&word.to_le_bytes()[..1usize << width]);
        }
    }
    u32_bytes(&mut out, suffixes.len())?;
    for (row, col, cps) in suffixes {
        u16_bytes(&mut out, row)?;
        u16_bytes(&mut out, col)?;
        u16_bytes(&mut out, cps.len())?;
        for cp in cps {
            out.extend_from_slice(&cp.to_le_bytes());
        }
    }
    Ok(out)
}

/// Stream a complete terminal snapshot, with Kitty pixels staged after READY.
/// Completed records may be written before an error.
pub fn encode(terminal: &Terminal, destination: &mut impl Write) -> io::Result<()> {
    encode_inner(terminal, destination, true)
}
fn encode_inner(
    terminal: &Terminal,
    destination: &mut impl Write,
    graphics: bool,
) -> io::Result<()> {
    let continuation = terminal.parser.continuation().map_err(invalid)?;
    rustty_parser::Parser::validate_continuation_with_tmux(&continuation, terminal.tmux_strings)
        .map_err(invalid)?;
    destination.write_all(MAGIC)?;
    record(destination, 1, &encode_terminal(terminal)?)?;
    if let Some([mode, format]) = terminal.metadata.saved_mouse {
        let mut payload = vec![1];
        payload.extend_from_slice(&mode.to_le_bytes());
        payload.extend_from_slice(&format.to_le_bytes());
        record(destination, SAVED_MOUSE, &payload)?;
    }
    if terminal.metadata.rectangular_attributes {
        record(destination, ATTRIBUTE_EXTENT, &[1, 2])?;
    }
    if !terminal.program_status().is_empty() {
        let mut payload = vec![1];
        serde_json::to_writer(&mut payload, terminal.program_status()).map_err(invalid)?;
        if payload.len() > MAX_PROGRAM_STATUS_BYTES {
            return Err(invalid("program status exceeds snapshot limit"));
        }
        record(destination, PROGRAM_STATUS, &payload)?;
    }
    if !terminal.pane_metadata.details.is_empty() {
        let mut payload = vec![1];
        serde_json::to_writer(&mut payload, &terminal.pane_metadata.details).map_err(invalid)?;
        if payload.len() > MAX_PANE_DETAILS_BYTES {
            return Err(invalid("pane details exceed snapshot limit"));
        }
        record(destination, PANE_DETAILS, &payload)?;
    }
    let screens = [Some(&terminal.primary), terminal.alternate.as_ref()];
    let mut plans = screens
        .iter()
        .enumerate()
        .map(|(key, screen)| {
            screen
                .filter(|screen| graphics && kitty::has_state(screen))
                .map(|screen| kitty::Plan::new(screen, key))
        })
        .collect::<Vec<_>>();
    for (key, screen) in screens.iter().enumerate() {
        if let Some(screen) = screen {
            let rows: Vec<_> = screen.all_rows().collect();
            let mut start = 0;
            let mut active_page = 0;
            for page in &screen.pages.pages {
                if start + usize::from(page.rows) > screen.history_len() {
                    break;
                }
                start += usize::from(page.rows);
                active_page += 1;
            }
            record(
                destination,
                2,
                &encode_screen(screen, key, screen.pages.pages.len() - active_page)?,
            )?;
            for page in screen.pages.pages.iter().skip(active_page) {
                let end = start + usize::from(page.rows);
                record(destination, 3, &encode_page(&rows[start..end], page)?)?;
                encode_text_spans(destination, &rows[start..end])?;
                start = end;
            }
            if let Some(plan) = &plans[key] {
                plan.storage(destination)?;
            }
            let mut shapes = vec![1, key as u8];
            shapes.extend_from_slice(&screen.pointer_shapes.0);
            record(destination, POINTER_SHAPES, &shapes)?;
            encode_extra_cursors(destination, screen, key)?;
        }
    }
    record(destination, 7, &continuation)?;
    record(destination, 5, &[])?;
    if let Some(plan) = &mut plans[usize::from(terminal.alternate_active)] {
        plan.viewport_payloads(destination)?;
    }
    for (key, screen) in screens.iter().enumerate() {
        if let Some(screen) = screen {
            let rows: Vec<_> = screen.all_rows().collect();
            let mut start = 0;
            let mut history_pages = Vec::new();
            for page in &screen.pages.pages {
                let end = start + usize::from(page.rows);
                if end > screen.history_len() {
                    break;
                }
                history_pages.push((page, start, end));
                start = end;
            }
            let mut header = Vec::new();
            u16_bytes(&mut header, key)?;
            u32_bytes(&mut header, history_pages.len())?;
            record(destination, 4, &header)?;
            for (index, (page, start, end)) in history_pages.into_iter().enumerate().rev() {
                record(destination, 3, &encode_page(&rows[start..end], page)?)?;
                encode_text_spans(destination, &rows[start..end])?;
                if let Some(plan) = &mut plans[key] {
                    plan.page(destination, index)?;
                }
            }
        }
    }
    for plan in plans.iter_mut().flatten() {
        plan.remaining_payloads(destination)?;
    }
    record(destination, 6, &[])
}
pub fn encode_to_vec(terminal: &Terminal) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    encode(terminal, &mut result)?;
    Ok(result)
}
/// A cell checkpoint for carriers that serialize Kitty graphics separately.
pub fn encode_without_graphics_to_vec(terminal: &Terminal) -> io::Result<Vec<u8>> {
    let mut result = Vec::new();
    encode_inner(terminal, &mut result, false)?;
    Ok(result)
}

/// Allocation policies are checked before trusting wire lengths or dimensions.
#[derive(Clone, Copy, Debug)]
pub struct DecodeOptions {
    /// Restore tmux legacy rename/APC strings in the pending input tail.
    pub tmux_strings: bool,
    pub max_record_bytes: usize,
    /// Bounds incoming replay bytes; the restored parser keeps its normal limit.
    pub max_continuation_bytes: usize,
    pub max_cells: usize,
    /// Maximum explicit-width UTF-8 source bytes across all decoded pages.
    pub max_text_span_bytes: usize,
    /// Maximum decoded RGBA, indexed source, and animation storage per screen.
    pub max_graphics_bytes: usize,
}
impl Default for DecodeOptions {
    fn default() -> Self {
        Self {
            tmux_strings: false,
            max_record_bytes: 8 * 1024 * 1024,
            max_continuation_bytes: 8 * 1024 * 1024,
            max_cells: 1024 * 1024,
            max_text_span_bytes: 64 * 1024 * 1024,
            max_graphics_bytes: 320_000_000,
        }
    }
}

pub(crate) struct Slice<'a> {
    data: &'a [u8],
    offset: usize,
}
impl<'a> Slice<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, offset: 0 }
    }
    pub(crate) fn take(&mut self, count: usize) -> io::Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(count)
            .ok_or_else(|| invalid("snapshot length overflow"))?;
        let result = self
            .data
            .get(self.offset..end)
            .ok_or_else(|| io::Error::from(io::ErrorKind::UnexpectedEof))?;
        self.offset = end;
        Ok(result)
    }
    pub(crate) fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }
    pub(crate) fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub(crate) fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    pub(crate) fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    pub(crate) fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    pub(crate) fn string(&mut self) -> io::Result<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    pub(crate) fn finish(&self) -> io::Result<()> {
        if self.offset == self.data.len() {
            Ok(())
        } else {
            Err(invalid("snapshot payload has trailing bytes"))
        }
    }
}

fn decode_bool(value: u8) -> Option<bool> {
    match value {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    }
}
pub(crate) fn decode_shape(value: u8) -> CursorShape {
    match value {
        0 => CursorShape::Bar,
        2 => CursorShape::Underline,
        3 => CursorShape::HollowBlock,
        _ => CursorShape::Block,
    }
}
fn decode_semantic(value: u8) -> SemanticContent {
    match value {
        1 => SemanticContent::Input,
        2 => SemanticContent::Prompt,
        _ => SemanticContent::Output,
    }
}
fn decode_charset(raw: u16) -> CharsetState {
    let slots = std::array::from_fn(|i| match (raw >> (i * 2)) & 3 {
        1 => Charset::Ascii,
        2 => Charset::British,
        3 => Charset::DecSpecial,
        _ => Charset::Utf8,
    });
    let single = usize::from((raw >> 12) & 7);
    CharsetState {
        slots,
        gl: usize::from((raw >> 8) & 3),
        gr: usize::from((raw >> 10) & 3),
        single: (1..=4).contains(&single).then(|| single - 1),
    }
}
fn decode_color(bytes: &[u8]) -> Option<Color> {
    match bytes {
        [0, 0, 0, 0] => Some(Color::Default),
        [1, i, 0, 0] => Some(Color::Indexed(*i)),
        [2, r, g, b] => Some(Color::Rgb(*r, *g, *b)),
        _ => None,
    }
}
fn decode_style(reader: &mut Slice<'_>) -> io::Result<Style> {
    let bytes = reader.take(16)?;
    let flags = u16::from_le_bytes(bytes[12..14].try_into().unwrap());
    let (Some(foreground), Some(background), Some(underline_color)) = (
        decode_color(&bytes[..4]),
        decode_color(&bytes[4..8]),
        decode_color(&bytes[8..12]),
    ) else {
        return Ok(Style::default());
    };
    if flags & 0xf800 != 0 || bytes[14..16] != [0, 0] || (flags >> 8) & 7 > 5 {
        return Ok(Style::default());
    }
    Ok(Style {
        foreground,
        background,
        underline_color,
        bold: flags & 1 != 0,
        italic: flags & 2 != 0,
        faint: flags & 4 != 0,
        blink: flags & 8 != 0,
        inverse: flags & 16 != 0,
        invisible: flags & 32 != 0,
        strikethrough: flags & 64 != 0,
        overline: flags & 128 != 0,
        underline: match (flags >> 8) & 7 {
            1 => Underline::Single,
            2 => Underline::Double,
            3 => Underline::Curly,
            4 => Underline::Dotted,
            5 => Underline::Dashed,
            _ => Underline::None,
        },
        tmux_ansi: 0,
        tmux_tab: 0,
    })
}
fn decode_link(reader: &mut Slice<'_>, allow_none: bool) -> io::Result<Option<Link>> {
    let kind = reader.u8()?;
    let id = match kind {
        0 if allow_none => return Ok(None),
        1 => HyperlinkId::Implicit(reader.u32()?),
        2 => HyperlinkId::Explicit(reader.string()?.to_vec()),
        _ => return Err(invalid("unknown snapshot hyperlink kind")),
    };
    let uri = reader.string()?.to_vec();
    if uri.is_empty() || matches!(&id,HyperlinkId::Explicit(id) if id.is_empty()) {
        return Ok(None);
    }
    Ok(Some(Link { id, uri }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HistoryProgress {
    /// Zero for primary, one for alternate.
    pub screen: u8,
    /// Zero when a validated page was dropped after live state changed.
    pub rows: usize,
    pub remaining_pages: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageProgress {
    pub screen: u8,
    pub image_id: u32,
    pub frame: u32,
    /// Bytes attached, or zero when live changes or a budget discarded the image.
    pub bytes: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Progress {
    Page(HistoryProgress),
    Image(ImageProgress),
}
struct Sequence {
    key: usize,
    remaining: u32,
    apply: bool,
}

type DecodedPage = Page;

/// Read through READY first, then apply one history page per `next_history`.
/// Failed decoders cannot resume. FINISH leaves following transport bytes unread.
pub struct Decoder<R> {
    source: R,
    options: DecodeOptions,
    started: bool,
    failed: bool,
    finished: bool,
    cols: u16,
    identities: [Option<u64>; 2],
    history_rows: [u64; 2],
    history_seen: [bool; 2],
    history_remaining: usize,
    sequence: Option<Sequence>,
    cells: usize,
    text_span_bytes: usize,
    header: Option<([u8; 10], usize)>,
    images: [kitty::Targets; 2],
}
impl<R: Read> Decoder<R> {
    pub fn new(source: R, options: DecodeOptions) -> Self {
        Self {
            source,
            options,
            started: false,
            failed: false,
            finished: false,
            cols: 0,
            identities: [None; 2],
            history_rows: [0; 2],
            history_seen: [false; 2],
            history_remaining: 0,
            sequence: None,
            cells: 0,
            text_span_bytes: 0,
            header: None,
            images: Default::default(),
        }
    }
    pub fn history_rows(&self) -> [u64; 2] {
        self.history_rows
    }
    pub fn into_inner(self) -> R {
        self.source
    }
    fn read_header(&mut self) -> io::Result<([u8; 10], usize)> {
        loop {
            let mut header = [0u8; 10];
            self.source.read_exact(&mut header)?;
            let tag = u16::from_le_bytes(header[..2].try_into().unwrap());
            let len = u32::from_le_bytes(header[2..6].try_into().unwrap()) as usize;
            let limit = if tag == kitty::PAYLOAD {
                400 * 1024 * 1024 + 18
            } else if tag == kitty::INDEXED_PAYLOAD {
                self.options
                    .max_record_bytes
                    .min(kitty::INDEXED_CHUNK_BYTES + kitty::INDEXED_HEADER_BYTES)
            } else if tag == PROGRAM_STATUS {
                self.options.max_record_bytes.min(MAX_PROGRAM_STATUS_BYTES)
            } else if tag == PANE_DETAILS {
                self.options.max_record_bytes.min(MAX_PANE_DETAILS_BYTES)
            } else if tag == TEXT_SPANS {
                self.options.max_record_bytes.min(TEXT_SPAN_CHUNK_BYTES)
            } else if tag == EXTRA_CURSORS {
                self.options
                    .max_record_bytes
                    .min(self.options.max_cells.saturating_add(14))
            } else {
                self.options.max_record_bytes
            };
            if len > limit || tag == 7 && len > self.options.max_continuation_bytes {
                return Err(invalid("snapshot record exceeds allocation policy"));
            }
            if (1..=10).contains(&tag)
                || matches!(
                    tag,
                    POINTER_SHAPES
                        | SAVED_MOUSE
                        | ATTRIBUTE_EXTENT
                        | PROGRAM_STATUS
                        | PANE_DETAILS
                        | TEXT_SPANS
                        | EXTRA_CURSORS
                        | kitty::INDEXED
                        | kitty::INDEXED_PAYLOAD
                )
            {
                return Ok((header, len));
            }
            let mut remaining = len;
            let mut buffer = [0; 8192];
            let mut actual = crc32c::crc32c(&header[..6]);
            while remaining > 0 {
                let count = remaining.min(buffer.len());
                self.source.read_exact(&mut buffer[..count])?;
                actual = crc32c::crc32c_append(actual, &buffer[..count]);
                remaining -= count;
            }
            if actual != u32::from_le_bytes(header[6..].try_into().unwrap()) {
                return Err(invalid("snapshot checksum mismatch"));
            }
        }
    }
    fn peek_tag(&mut self) -> io::Result<u16> {
        if self.header.is_none() {
            self.header = Some(self.read_header()?);
        }
        Ok(u16::from_le_bytes(
            self.header.as_ref().unwrap().0[..2].try_into().unwrap(),
        ))
    }
    fn record(&mut self, expected: u16) -> io::Result<Vec<u8>> {
        let (header, len) = match self.header.take() {
            Some(header) => header,
            None => self.read_header()?,
        };
        if u16::from_le_bytes(header[..2].try_into().unwrap()) != expected {
            return Err(invalid("unexpected snapshot record tag"));
        }
        let mut payload = Vec::new();
        payload
            .try_reserve_exact(len)
            .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        payload.resize(len, 0);
        self.source.read_exact(&mut payload)?;
        let actual = crc32c::crc32c_append(crc32c::crc32c(&header[..6]), &payload);
        if actual != u32::from_le_bytes(header[6..].try_into().unwrap()) {
            return Err(invalid("snapshot checksum mismatch"));
        }
        Ok(payload)
    }
    fn marker(&mut self, tag: u16) -> io::Result<()> {
        if self.record(tag)?.is_empty() {
            Ok(())
        } else {
            Err(invalid("snapshot marker is not empty"))
        }
    }

    pub fn ready(&mut self) -> io::Result<Terminal> {
        if self.started || self.failed {
            return Err(invalid("snapshot decoder already started"));
        }
        self.started = true;
        let result = self.ready_inner();
        self.failed = result.is_err();
        result
    }

    /// Set the cumulative cell budget after the active screens have passed
    /// `ready`'s original dimension and allocation limits. The budget includes
    /// those active cells as well as all subsequently decoded history pages.
    /// Other record, continuation, and graphics limits remain unchanged.
    pub fn set_history_cell_budget(&mut self, max_cells: usize) -> io::Result<()> {
        if !self.started || self.failed || self.finished {
            return Err(invalid("snapshot decoder is not ready"));
        }
        if max_cells < self.cells {
            return Err(invalid("snapshot cell budget is below decoded cells"));
        }
        self.options.max_cells = max_cells;
        Ok(())
    }

    fn ready_inner(&mut self) -> io::Result<Terminal> {
        let mut magic = [0u8; 10];
        self.source.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(invalid("invalid GHOSTSNP magic or version"));
        }
        let payload = self.record(1)?;
        let mut r = Slice::new(&payload);
        let cols = r.u16()?;
        let rows = r.u16()?;
        if cols == 0 || rows == 0 || usize::from(cols) * usize::from(rows) > self.options.max_cells
        {
            return Err(invalid("invalid or excessive snapshot dimensions"));
        }
        let width = r.u32()?;
        let height = r.u32()?;
        let mut margins = Margins {
            top: r.u16()?.into(),
            bottom: r.u16()?.into(),
            left: r.u16()?.into(),
            right: r.u16()?.into(),
        };
        if margins.top > margins.bottom || margins.bottom >= usize::from(rows) {
            margins.top = 0;
            margins.bottom = usize::from(rows) - 1;
        }
        if margins.left > margins.right || margins.right >= usize::from(cols) {
            margins.left = 0;
            margins.right = usize::from(cols) - 1;
        }
        let status = r.u8()? == 1;
        let active = r.u16()?;
        let screen_count = r.u16()?;
        if !matches!(screen_count, 1 | 2) {
            return Err(invalid("invalid snapshot screen count"));
        }
        let previous_char = char::from_u32(r.u32()?);
        let mut m = TerminalMetadata {
            cursor_is_default: r.u8()? != 0,
            cursor_default_shape: match r.u8()? {
                v @ 0..=3 => v,
                _ => 1,
            },
            cursor_default_blink: decode_bool(r.u8()?),
            shell_redraw: match r.u8()? {
                v @ 0..=2 => v,
                _ => 0,
            },
            ..TerminalMetadata::default()
        };
        let modify_other_keys = r.u8()? == 1;
        let mouse_mode = match r.u8()? {
            1 => 9,
            2 => 1000,
            3 => 1002,
            4 => 1003,
            _ => 0,
        };
        let mouse_format = match r.u8()? {
            1 => 1005,
            2 => 1006,
            3 => 1015,
            4 => 1016,
            _ => 0,
        };
        m.mouse_shift_capture = decode_bool(r.u8()?);
        let legacy_mouse_shape = match r.u8()? {
            v @ 0..=33 => v,
            _ => 8,
        };
        m.password_input = r.u8()? == 1;
        let modes = Modes::from_packed([r.u64()?, r.u64()?, r.u64()?]);
        for color in &mut m.colors {
            for value in color {
                let present = r.u8()? == 1;
                let rgb = r.array()?;
                *value = present.then_some(rgb);
            }
        }
        let policy = |raw: u64| {
            if raw == u64::MAX {
                None
            } else {
                Some(usize::try_from(raw).unwrap_or(usize::MAX))
            }
        };
        let limits = ScrollbackLimits {
            bytes: policy(r.u64()?),
            lines: policy(r.u64()?),
        };
        let mut terminal = Terminal::with_limits(cols, rows, limits);
        terminal.width_px = width;
        terminal.height_px = height;
        terminal.margins = margins;
        terminal.status_display = status;
        terminal.previous_char = previous_char;
        terminal.modify_other_keys = modify_other_keys;
        terminal.mouse_mode = mouse_mode;
        terminal.mouse_format = mouse_format;
        terminal.modes = modes;
        let tabs = r.take(usize::from(cols).div_ceil(8))?;
        terminal.tabstops = (0..usize::from(cols))
            .map(|i| tabs[i / 8] & (1 << (i % 8)) != 0)
            .collect();
        m.original_palette.clear();
        for _ in 0..256 {
            m.original_palette.push(r.array()?);
        }
        m.palette_overrides = r.array()?;
        terminal.palette = m.original_palette.clone();
        for i in 0..256 {
            if m.palette_overrides[i / 8] & (1 << (i % 8)) != 0 {
                terminal.palette[i] = r.array()?;
            }
        }
        for (raw, text) in [
            (&mut m.pwd_raw, &mut terminal.working_directory),
            (&mut m.title_raw, &mut terminal.title),
        ] {
            let bytes = r.string()?;
            *text = String::from_utf8_lossy(bytes).into_owned();
            *raw = std::str::from_utf8(bytes).is_err().then(|| bytes.to_vec());
        }
        r.finish()?;
        terminal.background = m.colors[0][1].or(m.colors[0][0]).unwrap_or([0; 3]);
        terminal.foreground = m.colors[1][1].or(m.colors[1][0]).unwrap_or([255; 3]);
        terminal.cursor_color = m.colors[2][1].or(m.colors[2][0]);
        terminal.metadata = m;
        if self.peek_tag()? == SAVED_MOUSE {
            let payload = self.record(SAVED_MOUSE)?;
            if payload.len() != 5 || payload[0] != 1 {
                return Err(invalid("invalid saved mouse record"));
            }
            let mode = u16::from_le_bytes(payload[1..3].try_into().unwrap());
            let format = u16::from_le_bytes(payload[3..5].try_into().unwrap());
            if !matches!(mode, 0 | 9 | 1000 | 1002 | 1003)
                || !matches!(format, 0 | 1005 | 1006 | 1015 | 1016)
            {
                return Err(invalid("invalid saved mouse mode"));
            }
            terminal.metadata.saved_mouse = Some([mode, format]);
        }
        if self.peek_tag()? == ATTRIBUTE_EXTENT {
            let payload = self.record(ATTRIBUTE_EXTENT)?;
            if payload.as_slice() != [1, 2] {
                return Err(invalid("invalid attribute extent record"));
            }
            terminal.metadata.rectangular_attributes = true;
        }
        if self.peek_tag()? == PROGRAM_STATUS {
            let payload = self.record(PROGRAM_STATUS)?;
            if payload.first() != Some(&1) {
                return Err(invalid("invalid program status record version"));
            }
            Arc::make_mut(&mut terminal.pane_metadata).program_status =
                serde_json::from_slice(&payload[1..]).map_err(invalid)?;
        }
        if self.peek_tag()? == PANE_DETAILS {
            let payload = self.record(PANE_DETAILS)?;
            if payload.first() != Some(&1) {
                return Err(invalid("invalid pane details record version"));
            }
            let details: crate::pane_metadata::Details =
                serde_json::from_slice(&payload[1..]).map_err(invalid)?;
            if !details.validate() {
                return Err(invalid("invalid pane details record"));
            }
            Arc::make_mut(&mut terminal.pane_metadata).details = details;
        }
        let mut seen = [false; 2];
        for _ in 0..screen_count {
            let (key, screen, extent) =
                self.screen(cols, rows, limits, &terminal.modes, legacy_mouse_shape)?;
            if key >= usize::from(screen_count) || seen[key] {
                return Err(invalid("unexpected or duplicate snapshot screen"));
            }
            seen[key] = true;
            self.history_rows[key] = extent;
            self.identities[key] = Some(screen.metadata.identity);
            if key == 0 {
                terminal.primary = screen;
            } else {
                terminal.alternate = Some(screen);
            }
        }
        terminal.alternate_active = active == 1 && screen_count == 2;
        let continuation = self.record(7)?;
        rustty_parser::Parser::validate_continuation_with_tmux(
            &continuation,
            self.options.tmux_strings,
        )
        .map_err(invalid)?;
        terminal.set_tmux_strings(self.options.tmux_strings);
        self.marker(5)?;
        if !terminal.feed(&continuation).is_empty() {
            return Err(invalid("snapshot continuation emitted an effect"));
        }
        self.cols = cols;
        self.history_remaining = screen_count.into();
        Ok(terminal)
    }

    fn screen(
        &mut self,
        cols: u16,
        rows: u16,
        limits: ScrollbackLimits,
        modes: &Modes,
        legacy_mouse_shape: u8,
    ) -> io::Result<(usize, Screen, u64)> {
        let payload = self.record(2)?;
        let mut r = Slice::new(&payload);
        let key = usize::from(r.u16()?);
        if key > 1 {
            return Err(invalid("invalid snapshot screen key"));
        }
        let count = r.u16()?;
        if count == 0 {
            return Err(invalid("snapshot screen has no pages"));
        }
        let extent = r.u64()?;
        let x = usize::from(r.u16()?);
        let y = usize::from(r.u16()?);
        let shape = match r.u8()? {
            v @ 0..=3 => v,
            _ => 1,
        };
        let flags = r.u8()?;
        let pen = decode_style(&mut r)?;
        let mut screen = Screen::with_pages(
            cols.into(),
            rows.into(),
            if key == 0 {
                limits
            } else {
                ScrollbackLimits::NONE
            },
            PageList::default(),
        );
        screen.cursor = Cursor {
            col: x.min(usize::from(cols) - 1),
            row: y.min(usize::from(rows) - 1),
            shape: decode_shape(shape),
            visible: modes.dec(25),
            blink: modes.dec(12),
            pending_wrap: flags & 1 != 0,
            protected: flags & 2 != 0,
            semantic: decode_semantic((flags >> 2) & 3),
            style: pen,
            ..Cursor::default()
        };
        let m = &mut screen.metadata;
        m.cursor_clear_eol = flags & 16 != 0;
        m.hyperlink_implicit_id = r.u32()?;
        screen.charset = decode_charset(r.u16()?);
        m.protected_mode = match r.u8()? {
            v @ 0..=2 => v,
            _ => 0,
        };
        screen.iso_protection = m.protected_mode == 1;
        let index = match r.u8()? {
            v @ 0..=7 => v,
            _ => 0,
        };
        let mut keyboard_flags = r.array()?;
        for flags in &mut keyboard_flags {
            *flags &= 31;
        }
        screen.kitty_keyboard = KittyKeyboard {
            flags: keyboard_flags,
            index,
        };
        let click = r.array::<2>()?;
        m.semantic_click = if matches!(click, [0, 0] | [1, 0..=1] | [2, 0..=3]) {
            click
        } else {
            [0, 0]
        };
        let has_saved = r.u8()? != 0;
        if has_saved {
            let col = usize::from(r.u16()?).min(usize::from(cols) - 1);
            let row = usize::from(r.u16()?).min(usize::from(rows) - 1);
            let style = decode_style(&mut r)?;
            let flags = r.u8()?;
            let charset = decode_charset(r.u16()?);
            screen.saved_cursor = Some(SavedCursor {
                cursor: Cursor {
                    col,
                    row,
                    style,
                    protected: flags & 1 != 0,
                    pending_wrap: flags & 2 != 0,
                    ..screen.cursor.clone()
                },
                origin: flags & 4 != 0,
                charset,
            });
        }
        if let Some(link) = decode_link(&mut r, true)? {
            screen.cursor.hyperlink = Some(Arc::new(HyperlinkData::new(&link.uri, Some(link.id))));
        }
        r.finish()?;
        let mut next_id = 0;
        for i in 0..count {
            let mut page = self.page(i == count - 1)?;
            for id in &mut page.row_ids[..usize::from(page.rows)] {
                *id = next_id;
                next_id += 1;
            }
            screen.pages.push(page);
        }
        if screen.pages.total_rows() < usize::from(rows) {
            return Err(invalid("snapshot pages do not cover active rows"));
        }
        screen.next_row = next_id;
        screen.restore_semantic_prompt_seen();
        let cursor_cols = usize::from(cols).min(screen.row(screen.cursor.row).cells.len());
        screen.cursor.col = x.min(cursor_cols - 1);
        screen.sync_cursor_resources();
        if self.peek_tag()? == kitty::STORAGE {
            let payload = self.record(kitty::STORAGE)?;
            let indexed = if self.peek_tag()? == kitty::INDEXED {
                Some(self.record(kitty::INDEXED)?)
            } else {
                None
            };
            self.images[key] = kitty::decode_storage(
                &payload,
                &mut screen,
                key,
                self.options.max_graphics_bytes,
                indexed.as_deref(),
            )?;
        }
        screen.pointer_shapes = if self.peek_tag()? == POINTER_SHAPES {
            let payload = self.record(POINTER_SHAPES)?;
            if payload.get(..2) != Some(&[1, key as u8]) {
                return Err(invalid("invalid pointer shape record"));
            }
            crate::input::PointerShapes::try_from(payload[2..].to_vec()).map_err(invalid)?
        } else {
            // Older snapshots only know a terminal-wide shape. Seed each screen
            // with that value so switching screens preserves the old behavior.
            crate::input::PointerShapes(vec![legacy_mouse_shape])
        };
        if self.peek_tag()? == EXTRA_CURSORS {
            let payload = self.record(EXTRA_CURSORS)?;
            let mut data = Slice::new(&payload);
            if data.u8()? != 1 || usize::from(data.u8()?) != key {
                return Err(invalid("invalid extra cursor record"));
            }
            let colors = crate::extra_cursors::Colors {
                cursor: decode_extra_cursor_color(data.array()?)?,
                text: decode_extra_cursor_color(data.array()?)?,
            };
            let count = data.u32()? as usize;
            if count != 0 && Some(count) != screen.columns.checked_mul(screen.height()) {
                return Err(invalid("invalid extra cursor grid length"));
            }
            let bytes = data.take(count)?.to_vec();
            data.finish()?;
            screen.extra_cursors = crate::extra_cursors::State::from_bytes(
                screen.columns,
                screen.height(),
                colors,
                bytes,
            )
            .map_err(invalid)?;
        }
        Ok((key, screen, extent))
    }

    fn page(&mut self, tail: bool) -> io::Result<DecodedPage> {
        let payload = self.record(3)?;
        let mut page = self.decode_page(&payload, tail)?;
        self.text_spans(&mut page)?;
        Ok(page)
    }
    fn text_spans(&mut self, page: &mut Page) -> io::Result<()> {
        if self.peek_tag()? != TEXT_SPANS {
            return Ok(());
        }
        loop {
            let payload = self.record(TEXT_SPANS)?;
            let mut r = Slice::new(&payload);
            if r.u8()? != 1 {
                return Err(invalid("invalid text span version"));
            }
            let last = r.u8()?;
            if last > 1 || r.offset == payload.len() {
                return Err(invalid("invalid text span chunk"));
            }
            while r.offset < payload.len() {
                let row = usize::from(r.u16()?);
                let col = usize::from(r.u16()?);
                let width = r.u8()?;
                let bytes = usize::from(r.u16()?);
                let text = std::str::from_utf8(r.take(bytes)?).map_err(invalid)?;
                if !crate::page::valid_span_text(text) {
                    return Err(invalid("invalid text span source"));
                }
                self.text_span_bytes = self
                    .text_span_bytes
                    .checked_add(bytes)
                    .filter(|&n| n <= self.options.max_text_span_bytes)
                    .ok_or_else(|| invalid("text spans exceed allocation policy"))?;
                page.restore_span(row, col, width, Arc::from(text))
                    .map_err(invalid)?;
            }
            if last == 1 {
                if self.peek_tag()? == TEXT_SPANS {
                    return Err(invalid("text spans follow final chunk"));
                }
                return Ok(());
            }
            if self.peek_tag()? != TEXT_SPANS {
                return Err(invalid("incomplete text span chunks"));
            }
        }
    }
    fn decode_page(&mut self, payload: &[u8], tail: bool) -> io::Result<DecodedPage> {
        let mut r = Slice::new(payload);
        let cols = usize::from(r.u16()?);
        let rows = usize::from(r.u16()?);
        let style_count = r.u16()?;
        let link_count = r.u16()?;
        let style_capacity = r.u16()?;
        let hyperlink_bytes = r.u16()?;
        let capacity = PageCapacity {
            cols: cols as u16,
            rows: rows as u16,
            styles: style_capacity,
            hyperlink_bytes,
            hyperlink_cells: hyperlink_cells_from_hint(hyperlink_bytes, cols as u16, rows as u16),
            grapheme_bytes: r.u32()?,
            string_bytes: r.u32()?,
        };
        self.cells = self
            .cells
            .checked_add(
                cols.checked_mul(rows)
                    .ok_or_else(|| invalid("snapshot cell count overflow"))?,
            )
            .ok_or_else(|| invalid("snapshot cell count overflow"))?;
        if cols == 0 || rows == 0 || self.cells > self.options.max_cells {
            return Err(invalid("invalid or excessive snapshot page dimensions"));
        }
        let layout = capacity
            .layout()
            .map_err(|_| invalid("invalid snapshot page capacity"))?;
        let mut styles = HashMap::new();
        let mut style_admission = StyleAdmission::new(layout.styles_layout);
        for _ in 0..style_count {
            let id = r.u16()?;
            let value = decode_style(&mut r)?;
            if id != 0 {
                styles
                    .entry(id)
                    .or_insert_with(|| style_admission.acquire(value).unwrap_or(0));
            }
        }
        let mut links = HashMap::new();
        let mut link_admission = HyperlinkAdmission::new(
            layout.hyperlink_set_layout,
            layout.string_alloc_layout,
            layout.hyperlink_map_layout.capacity as usize * 80 / 100,
        );
        for _ in 0..link_count {
            let id = r.u16()?;
            let retain = id != 0 && !links.contains_key(&id);
            let value = decode_link(&mut r, false)?
                .and_then(|link| link_admission.decode(&link, retain).ok())
                .unwrap_or(0);
            if retain {
                links.insert(id, value);
            }
        }
        // A restored tail can absorb new output in the same allocation.
        let capacity = if tail && layout.pooled(false) {
            capacity
                .fit_rows(layout.allocation_bytes(false))
                .unwrap_or(capacity)
        } else {
            capacity
        };
        let mut result = Page::new(capacity, rows as u16, 0);
        result.styles = style_admission;
        result.links = link_admission;
        for y in 0..rows {
            let flags = r.u8()?;
            let count = usize::from(r.u16()?);
            if count > cols {
                return Err(invalid("snapshot cell count exceeds row width"));
            }
            let width = usize::from((flags >> 4) & 3);
            result.row_ids[y] = y as u64;
            result.headers[y].set(RowHeader::WRAPPED, flags & 1 != 0);
            result.headers[y].set(RowHeader::CONTINUATION, flags & 2 != 0);
            result.headers[y].set_semantic(match (flags >> 2) & 3 {
                1 => SemanticContent::Prompt,
                2 => SemanticContent::Input,
                _ => SemanticContent::Output,
            });
            for col in 0..count {
                let bytes = r.take(1 << width)?;
                let mut data = [0u8; 8];
                data[..bytes.len()].copy_from_slice(bytes);
                let mut word = u64::from_le_bytes(data);
                if width < 2 {
                    word <<= 2;
                }
                let mut cell = Cell::from_bits(word);
                let id = styles.get(&cell.style_id()).copied().unwrap_or(0);
                cell.set_style_id(id);
                result.styles.retain(id);
                if word & 2 == 0 {
                    let content = ((word >> 2) & 0xffffff) as u32;
                    cell.set_codepoint(
                        (content != 0).then(|| char::from_u32(content).unwrap_or('\u{fffd}')),
                    );
                }
                cell.set_semantic(decode_semantic(((word >> 46) & 3) as u8));
                cell.set_hyperlink(false);
                let slot = result.slot(y, col);
                if let Some(&id) = links.get(&((word >> 48) as u16))
                    && id != 0
                    && result.links.retain_cell(id).is_ok()
                {
                    result.link_map.insert(slot as u32, id);
                    cell.set_hyperlink(true);
                }
                result.cells[slot] = cell;
                result.mark_cell(y, cell);
            }
            let cells = result.row_cells_mut(y);
            let gap_start = if flags & 1 != 0 {
                cells
                    .iter()
                    .rposition(|c| !c.spacer_head())
                    .map_or(0, |x| x + 1)
            } else {
                cols
            };
            for x in 0..cols {
                if x > 0 && cells[x - 1].width() == 2 && cells[x].width() != 0 {
                    cells[x - 1].set_width(1);
                }
                if cells[x].width() == 2 && x + 1 == cols
                    || cells[x].width() == 0 && (x == 0 || cells[x - 1].width() != 2)
                {
                    cells[x].set_width(1);
                }
                if cells[x].spacer_head() && x < gap_start {
                    cells[x].set_spacer_head(false);
                }
            }
        }
        let entries = r.u32()?;
        let mut graphemes = GraphemeAdmission::new(
            layout.grapheme_alloc_layout,
            layout.grapheme_map_layout.capacity as usize,
        );
        let mut assigned = std::collections::HashSet::new();
        for _ in 0..entries {
            let row = usize::from(r.u16()?);
            let col = usize::from(r.u16()?);
            let count = usize::from(r.u16()?);
            let bytes = r.take(
                count
                    .checked_mul(4)
                    .ok_or_else(|| invalid("snapshot suffix overflow"))?,
            )?;
            if row < usize::from(result.rows)
                && col < cols
                && let Some(base) = result.row_cells(row)[col].codepoint()
                && !assigned.contains(&(row, col))
            {
                let mut suffix = ['\0'; 64];
                let mut len = 0;
                for cp in bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter_map(|bytes| char::from_u32(u32::from_le_bytes(*bytes)))
                    .filter(|&cp| cp != '\0')
                    .take(suffix.len())
                {
                    suffix[len] = cp;
                    len += 1;
                }
                if len > 0
                    && let Ok(allocation) = graphemes.acquire(len as u8)
                {
                    let slot = result.slot(row, col);
                    result.grapheme_map.insert(slot as u32, allocation);
                    result.cells[slot].set_grapheme(true);
                    result.mark_cell(row, result.cells[slot]);
                    let text: String = std::iter::once(base)
                        .chain(suffix[..len].iter().copied())
                        .collect();
                    graphemes.set_text(allocation, text.into());
                    assigned.insert((row, col));
                }
            }
        }
        r.finish()?;
        let mut temporary: Vec<_> = styles.into_iter().collect();
        temporary.sort_unstable_by_key(|(wire_id, _)| *wire_id);
        for (_, id) in temporary {
            result.styles.release(id);
        }
        let mut temporary: Vec<_> = links.into_iter().collect();
        temporary.sort_unstable_by_key(|(wire_id, _)| *wire_id);
        for (_, id) in temporary {
            result.links.release(id);
        }
        result.graphemes = graphemes;
        for row in 0..usize::from(result.rows) {
            result.restore_blank(row);
        }
        result.refresh_charge();
        Ok(result)
    }

    /// Apply one page or image payload while preserving newer live state.
    pub fn next(&mut self, terminal: &mut Terminal) -> io::Result<Option<Progress>> {
        if !self.started || self.failed {
            return Err(invalid("snapshot decoder is not ready"));
        }
        if self.finished {
            return Ok(None);
        }
        let result = self.next_inner(terminal);
        self.failed = result.is_err();
        result
    }
    /// Compatibility iterator that also restores intervening image payloads.
    pub fn next_history(&mut self, terminal: &mut Terminal) -> io::Result<Option<HistoryProgress>> {
        loop {
            match self.next(terminal)? {
                Some(Progress::Page(page)) => return Ok(Some(page)),
                Some(Progress::Image(_)) => {}
                None => return Ok(None),
            }
        }
    }
    fn next_inner(&mut self, t: &mut Terminal) -> io::Result<Option<Progress>> {
        loop {
            if self.peek_tag()? == kitty::INDEXED_PAYLOAD {
                let payload = self.record(kitty::INDEXED_PAYLOAD)?;
                let progress =
                    kitty::decode_indexed_payload(&payload, t, &self.identities, &mut self.images)?;
                return Ok(Some(Progress::Image(progress)));
            }
            if self.peek_tag()? == kitty::PAYLOAD {
                let header = self.header.take().unwrap().0;
                let progress = kitty::decode_payload(
                    &mut self.source,
                    header,
                    t,
                    &self.identities,
                    &self.images,
                )?;
                if progress.bytes > 0 {
                    t.generation = t.generation.wrapping_add(1);
                }
                return Ok(Some(Progress::Image(progress)));
            }
            if let Some(mut sequence) = self.sequence.take()
                && sequence.remaining > 0
            {
                let payload = self.record(3)?;
                // Even discarded history must validate and account for optional sources.
                let decoded = if self.peek_tag()? == TEXT_SPANS {
                    let mut page = self.decode_page(&payload, false)?;
                    self.text_spans(&mut page)?;
                    Some(page)
                } else {
                    None
                };
                sequence.remaining -= 1;
                let target = if sequence.key == 0 {
                    Some(&mut t.primary)
                } else {
                    t.alternate.as_mut()
                };
                let mut count = 0;
                let mut image_page = None;
                if sequence.apply
                    && t.cols == self.cols
                    && let Some(screen) = target
                        .filter(|s| Some(s.metadata.identity) == self.identities[sequence.key])
                {
                    let mut page = if let Some(page) = decoded {
                        page
                    } else {
                        self.decode_page(&payload, false)?
                    };
                    let bytes = page.storage_bytes();
                    let allocation_bytes = page
                        .capacity
                        .layout()
                        .map_err(|_| invalid("invalid page layout"))?
                        .allocation_bytes(false);
                    let limits = screen.effective_limits();
                    let allowed = limits
                        .lines
                        .is_none_or(|max| usize::from(page.rows) + screen.history_len() <= max)
                        && limits.bytes.is_none_or(|max| {
                            allocation_bytes.saturating_add(screen.storage_bytes()) <= max
                        })
                        && screen
                            .memory_limit
                            .is_none_or(|max| bytes.saturating_add(screen.history_bytes()) <= max);
                    if allowed {
                        count = usize::from(page.rows);
                        for id in &mut page.row_ids[..count] {
                            *id = screen.next_row_id();
                        }
                        image_page = Some((page.columns, page.row_ids[..count].to_vec()));
                        screen.semantic_prompt_seen |= page.has_semantic_prompt();
                        screen.pages.prepend_page(page);
                        t.generation = t.generation.wrapping_add(1);
                    }
                }

                if self.peek_tag()? == kitty::PAGE_PLACEMENTS {
                    let data = self.record(kitty::PAGE_PLACEMENTS)?;
                    let target = if sequence.key == 0 {
                        Some(&mut t.primary)
                    } else {
                        t.alternate.as_mut()
                    };
                    kitty::decode_page(
                        &data,
                        sequence.key,
                        target.filter(|_| image_page.is_some()),
                        image_page,
                        &self.images[sequence.key],
                    )?;
                    if count > 0 {
                        t.generation = t.generation.wrapping_add(1);
                    }
                }
                if count == 0 {
                    sequence.apply = false;
                }
                let progress = HistoryProgress {
                    screen: sequence.key as u8,
                    rows: count,
                    remaining_pages: sequence.remaining,
                };
                self.sequence = Some(sequence);
                return Ok(Some(Progress::Page(progress)));
            }
            if self.history_remaining == 0 {
                self.marker(6)?;
                if !self.images.iter().all(kitty::indexed_complete) {
                    return Err(invalid("incomplete indexed snapshot payload"));
                }
                self.finished = true;
                return Ok(None);
            }
            let payload = self.record(4)?;
            let mut r = Slice::new(&payload);
            let key = usize::from(r.u16()?);
            let remaining = r.u32()?;
            r.finish()?;
            if key > 1 || self.identities[key].is_none() || self.history_seen[key] {
                return Err(invalid("unexpected or duplicate snapshot history key"));
            }
            self.history_seen[key] = true;
            self.history_remaining -= 1;
            self.sequence = Some(Sequence {
                key,
                remaining,
                apply: true,
            });
        }
    }
}

/// Restore a complete snapshot. Trailing bytes belong to the containing stream.
pub fn decode(source: impl Read, options: DecodeOptions) -> io::Result<Terminal> {
    let mut decoder = Decoder::new(source, options);
    let mut terminal = decoder.ready()?;
    while decoder.next(&mut terminal)?.is_some() {}
    Ok(terminal)
}

/// Restore one bounded snapshot and require EOF immediately after FINISH.
/// Checking EOF may block on a live stream; use `decode` for streaming input.
/// A rejected trailing byte remains unread in the supplied buffered reader.
pub fn decode_exact(mut source: impl BufRead, options: DecodeOptions) -> io::Result<Terminal> {
    let terminal = decode(&mut source, options)?;
    if source.fill_buf()?.is_empty() {
        Ok(terminal)
    } else {
        Err(invalid("trailing snapshot data"))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct TerminalMetadata {
    pub saved_mouse: Option<[u16; 2]>,
    pub rectangular_attributes: bool,
    pub title_raw: Option<Vec<u8>>,
    pub pwd_raw: Option<Vec<u8>>,
    pub colors: [[Option<[u8; 3]>; 2]; 3],
    pub original_palette: Vec<[u8; 3]>,
    pub palette_overrides: [u8; 32],
    pub cursor_is_default: bool,
    pub cursor_default_shape: u8,
    pub cursor_default_blink: Option<bool>,
    pub shell_redraw: u8,
    pub mouse_shift_capture: Option<bool>,
    pub password_input: bool,
}
impl Default for TerminalMetadata {
    fn default() -> Self {
        Self {
            saved_mouse: None,
            rectangular_attributes: false,
            title_raw: None,
            pwd_raw: None,
            colors: [[None; 2]; 3],
            original_palette: default_palette(),
            palette_overrides: [0; 32],
            cursor_is_default: true,
            cursor_default_shape: 1,
            cursor_default_blink: Some(false),
            shell_redraw: 0,
            mouse_shift_capture: None,
            password_input: false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ScreenMetadata {
    pub identity: u64,
    pub hyperlink_implicit_id: u32,
    pub protected_mode: u8,
    pub semantic_click: [u8; 2],
    pub cursor_clear_eol: bool,
}
impl Default for ScreenMetadata {
    fn default() -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        Self {
            identity: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            hyperlink_implicit_id: 0,
            protected_mode: 0,
            semantic_click: [0; 2],
            cursor_clear_eol: false,
        }
    }
}

#[cfg(test)]
#[path = "snapshot_hyperlink_tests.rs"]
mod hyperlink_tests;
