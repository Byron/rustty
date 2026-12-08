//! Plain text, VT and HTML exports with optional terminal/screen state replay.
use crate::{Color, GridPoint, Row, Screen, Selection, Style, Terminal, Underline};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    #[default]
    Plain,
    Vt,
    Html,
}

#[derive(Clone, Copy, Debug)]
pub struct CodepointMap<'a> {
    /// Inclusive Unicode range. The last matching entry takes precedence.
    pub range: [char; 2],
    pub replacement: Replacement<'a>,
}

#[derive(Clone, Copy, Debug)]
pub enum Replacement<'a> {
    Codepoint(char),
    String(&'a str),
}

#[derive(Clone, Copy, Debug)]
pub struct Options<'a> {
    pub emit: Format,
    pub unwrap: bool,
    /// VT output preserves trailing blank rows when trimming is disabled.
    pub trim: bool,
    pub background: Option<[u8; 3]>,
    pub foreground: Option<[u8; 3]>,
    /// Resolve indexed cell colors to RGB without changing terminal state.
    pub palette: Option<&'a [[u8; 3]; 256]>,
    pub codepoint_map: &'a [CodepointMap<'a>],
}
impl Default for Options<'_> {
    fn default() -> Self {
        Self {
            unwrap: true,
            ..Self::new(Format::Plain)
        }
    }
}

impl Options<'_> {
    /// Native full-export defaults. Selection convenience defaults additionally
    /// unwrap soft-wrapped rows; formatter constructors preserve screen rows.
    pub const fn new(emit: Format) -> Self {
        Self {
            emit,
            unwrap: false,
            trim: true,
            background: None,
            foreground: None,
            palette: None,
            codepoint_map: &[],
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Content {
    #[default]
    All,
    None,
    Selection(Selection),
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScreenExtra {
    pub cursor: bool,
    pub style: bool,
    pub hyperlink: bool,
    pub protection: bool,
    pub kitty_keyboard: bool,
    pub charsets: bool,
}

impl ScreenExtra {
    pub const NONE: Self = Self {
        cursor: false,
        style: false,
        hyperlink: false,
        protection: false,
        kitty_keyboard: false,
        charsets: false,
    };
    pub const STYLES: Self = Self {
        style: true,
        hyperlink: true,
        ..Self::NONE
    };
    pub const ALL: Self = Self {
        cursor: true,
        style: true,
        hyperlink: true,
        protection: true,
        kitty_keyboard: true,
        charsets: true,
    };
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TerminalExtra {
    pub palette: bool,
    pub modes: bool,
    pub scrolling_region: bool,
    pub tabstops: bool,
    pub pwd: bool,
    pub keyboard: bool,
    pub screen: ScreenExtra,
}

impl TerminalExtra {
    pub const NONE: Self = Self {
        palette: false,
        modes: false,
        scrolling_region: false,
        tabstops: false,
        pwd: false,
        keyboard: false,
        screen: ScreenExtra::NONE,
    };
    pub const STYLES: Self = Self {
        palette: true,
        screen: ScreenExtra::STYLES,
        ..Self::NONE
    };
    pub const ALL: Self = Self {
        palette: true,
        modes: true,
        scrolling_region: true,
        tabstops: true,
        pwd: true,
        keyboard: true,
        screen: ScreenExtra::ALL,
    };
}

impl Default for TerminalExtra {
    fn default() -> Self {
        Self::STYLES
    }
}

/// A physical page and coordinates within it at the time of an export.
/// Native formatting can map carried blank lines beyond a page's actual rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagePosition {
    pub page: usize,
    pub x: u32,
    pub y: u32,
}

/// One source position per output byte, including UTF-8, escapes and extras.
/// The screen borrow keeps these positions valid until the map is dropped.
/// Coordinates use eight bytes per output byte, plus one entry per page run.
pub struct ByteMap<'a> {
    screen: &'a Screen,
    points: Vec<[u32; 2]>,
    pages: Vec<(usize, usize)>,
    current_page: usize,
}

impl ByteMap<'_> {
    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    pub fn get(&self, offset: usize) -> Option<PagePosition> {
        let &[x, y] = self.points.get(offset)?;
        let run = self.pages.partition_point(|&(start, _)| start <= offset);
        let &(_, page) = self.pages.get(run.checked_sub(1)?)?;
        Some(PagePosition { page, x, y })
    }

    /// Resolve a byte to a cell. Returns None for an out-of-range byte or a
    /// native blank-line coordinate that falls outside its physical page.
    pub fn point(&self, offset: usize) -> Option<GridPoint> {
        let position = self.get(offset)?;
        let page = self.screen.pages.pages.get(position.page)?;
        if position.x >= u32::from(page.columns) || position.y >= u32::from(page.rows) {
            return None;
        }
        let top: usize = self
            .screen
            .pages
            .pages
            .iter()
            .take(position.page)
            .map(|page| usize::from(page.rows))
            .sum();
        self.screen
            .point(top + position.y as usize, position.x as usize)
    }

    fn fill(&mut self, end: usize, point: [u32; 2]) {
        if end == self.len() {
            return;
        }
        if self.pages.last().map(|&(_, page)| page) != Some(self.current_page) {
            self.pages.push((self.len(), self.current_page));
        }
        self.points.resize(end, point);
    }
}

struct Output<'a> {
    bytes: Vec<u8>,
    map: Option<ByteMap<'a>>,
}

impl<'a> Output<'a> {
    fn new(screen: Option<&'a Screen>) -> Self {
        Self {
            bytes: Vec::new(),
            map: screen.map(|screen| ByteMap {
                screen,
                points: Vec::new(),
                pages: Vec::new(),
                current_page: 0,
            }),
        }
    }

    fn map_to(&mut self, point: [u32; 2]) {
        if let Some(map) = &mut self.map {
            map.fill(self.bytes.len(), point);
        }
    }

    fn map_last(&mut self) {
        if let Some(map) = &mut self.map {
            let last = map
                .get(map.len().saturating_sub(1))
                .unwrap_or(PagePosition {
                    page: 0,
                    x: 0,
                    y: 0,
                });
            map.current_page = last.page;
            map.fill(self.bytes.len(), [last.x, last.y]);
        }
    }
}

/// Export one screen, including history, without changing it. Extras affect
/// only VT output. HTML retains one outer wrapper per physical page.
pub struct ScreenFormatter<'a> {
    pub screen: &'a Screen,
    pub options: Options<'a>,
    pub content: Content,
    pub extra: ScreenExtra,
}

impl<'a> ScreenFormatter<'a> {
    pub fn new(screen: &'a Screen, emit: Format) -> Self {
        Self {
            screen,
            options: Options::new(emit),
            content: Content::All,
            extra: ScreenExtra::NONE,
        }
    }

    /// None indicates invalid selection bounds. No-content exports still emit
    /// requested extras; all-content exports always include the entire screen.
    pub fn format(&self) -> Option<Vec<u8>> {
        let mut out = Output::new(None);
        self.format_into(&mut out)?;
        Some(out.bytes)
    }

    pub fn format_with_map(&self) -> Option<(Vec<u8>, ByteMap<'a>)> {
        let mut out = Output::new(Some(self.screen));
        self.format_into(&mut out)?;
        Some((out.bytes, out.map.unwrap()))
    }

    fn format_into(&self, out: &mut Output<'a>) -> Option<()> {
        match self.content {
            Content::None => {}
            Content::Selection(selection) => {
                self.screen
                    .format_selection_into(selection, self.options, out)?;
            }
            Content::All => self.screen.format_selection_into(
                Selection {
                    start: self.screen.point(0, 0)?,
                    end: self.screen.point(
                        self.screen.history_len() + self.screen.height() - 1,
                        self.screen.rows().next_back()?.cells.len() - 1,
                    )?,
                    rectangular: false,
                },
                self.options,
                out,
            )?,
        };
        if self.options.emit == Format::Vt {
            screen_extra(
                &mut out.bytes,
                self.screen,
                self.options,
                self.extra,
                self.screen.columns - 1,
            );
            out.map_last();
        }
        Some(())
    }
}

/// Export the currently active screen. By default styled exports include the
/// palette and current style/hyperlink; use ALL extras for state reconstruction.
/// Format both screens separately after a no-content terminal export if needed.
pub struct TerminalFormatter<'a> {
    pub terminal: &'a Terminal,
    pub options: Options<'a>,
    pub content: Content,
    pub extra: TerminalExtra,
}

impl<'a> TerminalFormatter<'a> {
    pub fn new(terminal: &'a Terminal, emit: Format) -> Self {
        Self {
            terminal,
            options: Options::new(emit),
            content: Content::All,
            extra: TerminalExtra::STYLES,
        }
    }

    pub fn format(&self) -> Option<Vec<u8>> {
        let mut out = Output::new(None);
        self.format_into(&mut out)?;
        Some(out.bytes)
    }

    pub fn format_with_map(&self) -> Option<(Vec<u8>, ByteMap<'a>)> {
        let mut out = Output::new(Some(self.terminal.screen()));
        self.format_into(&mut out)?;
        Some((out.bytes, out.map.unwrap()))
    }

    fn format_into(&self, out: &mut Output<'a>) -> Option<()> {
        let terminal = self.terminal;
        let emit = self.options.emit;
        if self.extra.palette {
            palette(&mut out.bytes, terminal, emit);
        }
        if emit == Format::Vt {
            if self.extra.modes {
                for ((private, number), current) in terminal.modes.changed() {
                    out.bytes.extend_from_slice(
                        format!(
                            "\x1b[{}{number}{}",
                            if private { "?" } else { "" },
                            if current { "h" } else { "l" }
                        )
                        .as_bytes(),
                    );
                }
            }
            if self.extra.tabstops {
                out.bytes.extend_from_slice(b"\x1b[3g");
                for (col, &enabled) in terminal.tabstops.iter().enumerate() {
                    if enabled {
                        out.bytes
                            .extend_from_slice(format!("\x1b[{}G\x1bH", col + 1).as_bytes());
                    }
                }
                out.bytes.extend_from_slice(b"\x1b[H");
            }
        }
        out.map_to([0, 0]);
        ScreenFormatter {
            screen: terminal.screen(),
            options: self.options,
            content: self.content,
            extra: ScreenExtra::NONE,
        }
        .format_into(out)?;
        if emit == Format::Vt {
            if self.extra.scrolling_region {
                let region = terminal.margins;
                if region.top != 0 || region.bottom != usize::from(terminal.rows) - 1 {
                    out.bytes.extend_from_slice(
                        format!("\x1b[{};{}r", region.top + 1, region.bottom + 1).as_bytes(),
                    );
                }
                if region.left != 0 || region.right != usize::from(terminal.cols) - 1 {
                    out.bytes.extend_from_slice(
                        format!("\x1b[{};{}s", region.left + 1, region.right + 1).as_bytes(),
                    );
                }
            }
            if self.extra.keyboard && terminal.modify_other_keys {
                out.bytes.extend_from_slice(b"\x1b[>4;2m");
            }
            if self.extra.pwd && !terminal.working_directory_bytes().is_empty() {
                out.bytes.extend_from_slice(b"\x1b]7;");
                out.bytes
                    .extend_from_slice(terminal.working_directory_bytes());
                out.bytes.extend_from_slice(b"\x1b\\");
            }
            screen_extra(
                &mut out.bytes,
                terminal.screen(),
                self.options,
                self.extra.screen,
                if self.extra.modes
                    && self.extra.scrolling_region
                    && terminal.screen().cursor.col <= terminal.margins.right
                {
                    terminal.margins.right
                } else {
                    terminal.screen().columns - 1
                },
            );
            if self.extra.screen.cursor && !terminal.metadata.cursor_is_default {
                let cursor = &terminal.screen().cursor;
                let shape = match cursor.shape {
                    crate::CursorShape::Block | crate::CursorShape::HollowBlock => 2,
                    crate::CursorShape::Underline => 4,
                    crate::CursorShape::Bar => 6,
                };
                out.bytes.extend_from_slice(
                    format!("\x1b[{} q", shape - u8::from(cursor.blink)).as_bytes(),
                );
            }
            out.map_last();
        }
        Some(())
    }
}

impl Terminal {
    pub fn formatter(&self, emit: Format) -> TerminalFormatter<'_> {
        TerminalFormatter::new(self, emit)
    }

    /// Export a selection with its palette and current style/hyperlink state.
    /// VT output can contain opaque hyperlink bytes, so it is not always UTF-8.
    /// This does not replace the active selection or change terminal state.
    pub fn format_selection(&self, selection: Selection, options: Options<'_>) -> Option<Vec<u8>> {
        TerminalFormatter {
            terminal: self,
            options,
            content: Content::Selection(selection),
            extra: TerminalExtra::STYLES,
        }
        .format()
    }
}

impl Screen {
    pub fn formatter(&self, emit: Format) -> ScreenFormatter<'_> {
        ScreenFormatter::new(self, emit)
    }

    /// Export inclusive bounds, retaining physical page breaks and native wide-cell rules.
    /// Screen exports reference palette indices; Terminal exports include the palette.
    pub fn format_selection(&self, selection: Selection, options: Options<'_>) -> Option<Vec<u8>> {
        ScreenFormatter {
            screen: self,
            options,
            content: Content::Selection(selection),
            extra: ScreenExtra::NONE,
        }
        .format()
    }

    fn format_selection_into(
        &self,
        selection: Selection,
        options: Options<'_>,
        out: &mut Output<'_>,
    ) -> Option<()> {
        let position = |point: crate::GridPoint| {
            let row = self.row_index_by_id(point.row)?;
            self.point(row, point.col).map(|_| (row, point.col))
        };
        let mut start = position(selection.start)?;
        let mut end = position(selection.end)?;
        if start > end {
            std::mem::swap(&mut start, &mut end);
        }
        if selection.rectangular && start.1 > end.1 {
            std::mem::swap(&mut start.1, &mut end.1);
        }
        let mut offset = 0;
        let mut trailing = (0, 0);
        for (page_index, page) in self.pages.pages.iter().enumerate() {
            let count = usize::from(page.rows);
            if offset <= end.0 && offset + count > start.0 {
                let top = (
                    start.0.saturating_sub(offset),
                    if selection.rectangular || start.0 >= offset {
                        start.1
                    } else {
                        0
                    },
                );
                let bottom = (
                    (end.0 - offset).min(count - 1),
                    if selection.rectangular || end.0 < offset + count {
                        end.1
                    } else {
                        usize::from(page.columns) - 1
                    },
                );
                if let Some(map) = &mut out.map {
                    map.current_page = page_index;
                }
                let rows = (0..count).map(|row| page.row(row)).collect::<Vec<_>>();
                trailing = format_page(
                    self,
                    out,
                    &rows,
                    (top, bottom),
                    selection.rectangular,
                    options,
                    trailing,
                );
            }
            offset += count;
            if offset > end.0 {
                break;
            }
        }
        if options.emit == Format::Vt && !options.trim {
            let count = trailing.0.saturating_sub(1);
            let (mut page, mut row) = self.pages.locate(end.0 - count);
            let previous = out
                .map
                .as_ref()
                .and_then(|map| map.get(map.len().saturating_sub(1)));
            for index in 0..count {
                out.bytes.extend_from_slice(b"\r\n");
                if let Some(map) = &mut out.map {
                    let position = PagePosition {
                        page,
                        x: 0,
                        y: row as u32,
                    };
                    let position = if index == 0 {
                        previous.unwrap_or(position)
                    } else {
                        position
                    };
                    map.current_page = position.page;
                    map.fill(out.bytes.len(), [position.x, position.y]);
                }
                row += 1;
                if row == usize::from(self.pages.pages[page].rows) {
                    page += 1;
                    row = 0;
                }
            }
        }
        Some(())
    }
}

fn palette(out: &mut Vec<u8>, terminal: &Terminal, emit: Format) {
    if emit == Format::Plain {
        return;
    }
    if emit == Format::Html {
        out.extend_from_slice(b"<style>:root{");
    }
    for (index, [r, g, b]) in terminal.palette.iter().enumerate() {
        let value = match emit {
            Format::Vt => format!("\x1b]4;{index};rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\"),
            Format::Html => format!("--vt-palette-{index}: #{r:02x}{g:02x}{b:02x};"),
            Format::Plain => unreachable!(),
        };
        out.extend_from_slice(value.as_bytes());
    }
    if emit == Format::Html {
        out.extend_from_slice(b"}</style>");
    }
}

fn screen_extra(
    out: &mut Vec<u8>,
    screen: &Screen,
    options: Options<'_>,
    extra: ScreenExtra,
    wrap_column: usize,
) {
    let cursor = &screen.cursor;
    if extra.cursor {
        if !screen.extra_cursors().is_default() {
            screen.extra_cursors().write_replay(out);
        }
        let wrapped = cursor.pending_wrap && cursor.col == wrap_column;
        let col = if wrapped {
            screen.row(cursor.row).cell_span(cursor.col).start
        } else {
            cursor.col
        };
        out.extend_from_slice(format!("\x1b[{};{}H", cursor.row + 1, col + 1).as_bytes());
        if wrapped {
            let point = crate::GridPoint {
                row: screen.row(cursor.row).id,
                col: cursor.col,
            };
            // CUP clears pending wrap. Replay the edge cell, including a wide
            // tail's leading cell, before restoring the requested cursor state.
            if let Some(bytes) = screen.format_selection(
                Selection {
                    start: point,
                    end: point,
                    rectangular: false,
                },
                options,
            ) {
                out.extend_from_slice(&bytes);
            }
        }
    }
    if extra.style {
        style_open(out, cursor.style, Format::Vt, None);
    }
    if extra.hyperlink
        && let Some(link) = &cursor.hyperlink
    {
        hyperlink_open(out, link.id.as_ref(), link.uri_bytes(), Format::Vt);
    }
    if extra.protection && cursor.protected {
        out.extend_from_slice(b"\x1b[1\"q");
    }
    let flags = screen.kitty_keyboard.current();
    if extra.kitty_keyboard && flags != 0 {
        out.extend_from_slice(format!("\x1b[={flags};1u").as_bytes());
    }
    if extra.charsets {
        use crate::screen::Charset;
        for (slot, charset) in screen.charset.slots.iter().enumerate() {
            let final_byte = match charset {
                Charset::Utf8 => continue,
                Charset::Ascii => b'B',
                Charset::British => b'A',
                Charset::DecSpecial => b'0',
            };
            out.extend_from_slice(&[0x1b, b"()*+"[slot], final_byte]);
        }
        out.extend_from_slice(match screen.charset.gl {
            1 => b"\x0e",
            2 => b"\x1bn",
            3 => b"\x1bo",
            _ => b"",
        });
        out.extend_from_slice(match screen.charset.gr {
            1 => b"\x1b~",
            3 => b"\x1b|",
            _ => b"",
        });
    }
}

fn format_page(
    screen: &Screen,
    out: &mut Output<'_>,
    rows: &[Row<'_>],
    bounds: ((usize, usize), (usize, usize)),
    rectangle: bool,
    options: Options<'_>,
    trailing: (usize, usize),
) -> (usize, usize) {
    let (start, mut end) = bounds;
    let (mut blank_rows, mut blank_cells) = if start == (0, 0) { trailing } else { (0, 0) };
    let width = rows[0].cells.len();
    if start.1 >= width {
        return (blank_rows, blank_cells);
    }
    end.1 = end.1.min(width - 1);
    if options.unwrap
        && !rectangle
        && rows[end.0].cells[end.1].spacer_head()
        && end.0 + 1 < rows.len()
    {
        end = (end.0 + 1, 0);
    }
    if start > end {
        return (blank_rows, blank_cells);
    }
    let map_base = out.bytes.len();
    if options.emit == Format::Html {
        out.bytes
            .extend_from_slice(b"<div style=\"font-family: monospace; white-space: pre;");
        for (property, color) in [
            ("background-color", options.background),
            ("color", options.foreground),
        ] {
            if let Some([r, g, b]) = color {
                out.bytes
                    .extend_from_slice(format!("{property}: #{r:02x}{g:02x}{b:02x};").as_bytes());
            }
        }
        out.bytes.extend_from_slice(b"\">");
    } else if options.emit == Format::Vt {
        for (code, color) in [(10, options.foreground), (11, options.background)] {
            if let Some([r, g, b]) = color {
                out.bytes.extend_from_slice(
                    format!("\x1b]{code};rgb:{r:02x}/{g:02x}/{b:02x}\x1b\\").as_bytes(),
                );
            }
        }
    }
    out.map_to([0, 0]);
    let mut style = Style::default();
    let mut hyperlink = None;
    for (y, row) in rows.iter().enumerate().take(end.0 + 1).skip(start.0) {
        let right = if rectangle || y == end.0 {
            end.1 + 1
        } else {
            width
        };
        let mut left = if rectangle || y == start.0 {
            start.1
        } else {
            0
        };
        if left > 0 {
            if row.cells[left].spacer_head() {
                continue;
            }
            left = row.cell_span(left).start;
        }
        let cells = &row.cells[left..right];
        if cells.iter().all(|cell| {
            cell.codepoint().is_none()
                && (options.emit != Format::Vt || cell.background().is_none())
        }) {
            blank_rows += 1;
            continue;
        }
        if blank_rows > 0 {
            if style != Style::default() {
                style_close(&mut out.bytes, options.emit);
                out.map_last();
                style = Style::default();
            }
            // Only this page's output can supply the preceding newline point.
            let previous = out
                .map
                .as_ref()
                .and_then(|map| map.points.get(map_base..)?.last())
                .copied()
                .unwrap_or([0, 0]);
            for offset in 0..blank_rows {
                out.bytes.extend_from_slice(if options.emit == Format::Vt {
                    b"\r\n"
                } else {
                    b"\n"
                });
                out.map_to(if offset == 0 {
                    previous
                } else {
                    [0, previous[1] + offset as u32]
                });
            }
            blank_rows = 0;
        }
        if !row.wrapped || !options.unwrap {
            blank_rows += 1;
        }
        if !row.wrap_continuation || !options.unwrap {
            blank_cells = 0;
        }
        let mut cells = cells.iter().enumerate().peekable();
        while let Some((index, cell)) = cells.next() {
            let point = [(left + index) as u32, y as u32];
            let span = row.cell_span(left + index);
            if cell.width() == 0 || span.start != left + index || cell.spacer_head() {
                continue;
            }
            let blank = !span.explicit
                && if options.emit == Format::Plain {
                    cell.codepoint().is_none() || (options.trim && cell.codepoint() == Some(' '))
                } else {
                    cell.codepoint().is_none()
                        && cell.width() == 1
                        && row.style(left + index) == Style::default()
                };
            if blank {
                blank_cells += 1;
                continue;
            }
            if blank_cells > 0 && options.emit == Format::Vt {
                if blank_cells <= index {
                    out.bytes
                        .extend_from_slice(format!("\x1b[{blank_cells}C").as_bytes());
                    out.map_to([point[0] - blank_cells as u32, point[1]]);
                    blank_cells = 0;
                } else if style != Style::default() {
                    // CUF cannot cross a wrap, so carried blanks need unstyled spaces.
                    style_close(&mut out.bytes, options.emit);
                    out.map_last();
                    style = Style::default();
                }
            }
            if blank_cells > 0 && options.emit == Format::Vt && hyperlink.take().is_some() {
                // Skipped cells carry no link, even when linked text surrounds them.
                hyperlink_close(&mut out.bytes, options.emit);
                out.map_last();
            }
            out.bytes.extend(std::iter::repeat_n(b' ', blank_cells));
            if let Some(map) = &mut out.map {
                // Native maps materialized blanks backwards from the next
                // printed cell, even when the run crosses a wrapped row.
                let mut blank = point;
                for _ in 0..blank_cells {
                    if blank[0] > 0 {
                        blank[0] -= 1;
                    } else if blank[1] > 0 {
                        blank[1] -= 1;
                        blank[0] = width as u32 - 1;
                    }
                    map.fill(map.len() + 1, blank);
                }
            }
            blank_cells = 0;
            if options.emit != Format::Plain && row.style(left + index) != style {
                if style != Style::default()
                    && (options.emit == Format::Html || row.style(left + index) == Style::default())
                {
                    style_close(&mut out.bytes, options.emit);
                    out.map_last();
                }
                style = row.style(left + index);
                if style != Style::default() {
                    style_open(&mut out.bytes, style, options.emit, options.palette);
                    out.map_to(point);
                }
            }
            if options.emit != Format::Plain {
                let link = row
                    .hyperlink(left + index)
                    .map(|link| (link.id.as_ref(), link.uri_bytes()));
                if link != hyperlink {
                    if hyperlink.is_some() && (options.emit == Format::Html || link.is_none()) {
                        hyperlink_close(&mut out.bytes, options.emit);
                        out.map_last();
                    }
                    hyperlink = link;
                    if let Some((id, uri)) = link {
                        hyperlink_open(&mut out.bytes, id, uri, options.emit);
                        out.map_to(point);
                    }
                }
            }
            if span.explicit {
                match options.emit {
                    Format::Plain => {}
                    Format::Vt => out.bytes.extend_from_slice(
                        format!("\x1b]66;w={};", span.width).as_bytes(),
                    ),
                    Format::Html => out.bytes.extend_from_slice(
                        format!(
                            "<span style=\"display: inline-block; width: {}ch; overflow: hidden; vertical-align: bottom;\">",
                            span.width
                        ).as_bytes(),
                    ),
                }
            }
            if options.emit == Format::Vt
                && let Some(background) = cell.background()
            {
                let mut run = 1;
                while cells
                    .peek()
                    .is_some_and(|(_, next)| next.background() == Some(background))
                {
                    cells.next();
                    run += 1;
                }
                out.bytes
                    .extend_from_slice(format!("\x1b[{run}X\x1b[{run}C").as_bytes());
            } else if cell.codepoint().is_none() {
                out.bytes.push(b' ');
            } else if !options.codepoint_map.is_empty() || options.emit == Format::Html {
                for cp in screen.cell_text(row, left + index).chars() {
                    let replacement = options
                        .codepoint_map
                        .iter()
                        .rev()
                        .find(|rule| rule.range[0] <= cp && cp <= rule.range[1])
                        .map(|rule| rule.replacement)
                        .unwrap_or(Replacement::Codepoint(cp));
                    match replacement {
                        Replacement::Codepoint(cp) => write_char(&mut out.bytes, cp, options.emit),
                        Replacement::String(text) => {
                            for cp in text.chars() {
                                write_char(&mut out.bytes, cp, options.emit);
                            }
                        }
                    }
                }
            } else {
                out.bytes
                    .extend_from_slice(screen.cell_text(row, left + index).as_bytes());
            }
            if span.explicit {
                out.bytes.extend_from_slice(match options.emit {
                    Format::Plain => b"",
                    Format::Vt => b"\x1b\\",
                    Format::Html => b"</span>",
                });
            }
            out.map_to(point);
        }
    }
    if style != Style::default() {
        style_close(&mut out.bytes, options.emit);
    }
    if hyperlink.is_some() {
        hyperlink_close(&mut out.bytes, options.emit);
    }
    if options.emit == Format::Html {
        out.bytes.extend_from_slice(b"</div>");
        blank_rows = blank_rows.saturating_sub(1);
    }
    out.map_last();
    (blank_rows, blank_cells)
}

fn hyperlink_open(out: &mut Vec<u8>, id: Option<&crate::HyperlinkId>, uri: &[u8], emit: Format) {
    match emit {
        Format::Plain => {}
        Format::Vt => {
            out.extend_from_slice(b"\x1b]8;");
            if let Some(crate::HyperlinkId::Explicit(id)) = id {
                out.extend_from_slice(b"id=");
                out.extend_from_slice(id);
            }
            out.push(b';');
            out.extend_from_slice(uri);
            out.extend_from_slice(b"\x1b\\");
        }
        Format::Html => {
            out.extend_from_slice(b"<a href=\"");
            let allowed = [b"http://".as_slice(), b"https://", b"mailto:", b"file://"];
            if allowed.iter().any(|prefix| {
                uri.get(..prefix.len())
                    .is_some_and(|scheme| scheme.eq_ignore_ascii_case(prefix))
            }) {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                for &byte in uri {
                    if (0x21..=0x7e).contains(&byte) {
                        html_char(out, char::from(byte));
                    } else {
                        out.extend_from_slice(&[
                            b'%',
                            HEX[usize::from(byte >> 4)],
                            HEX[usize::from(byte & 0xf)],
                        ]);
                    }
                }
            } else {
                out.push(b'#');
            }
            out.extend_from_slice(b"\">");
        }
    }
}

fn hyperlink_close(out: &mut Vec<u8>, emit: Format) {
    out.extend_from_slice(match emit {
        Format::Plain => b"",
        Format::Vt => b"\x1b]8;;\x1b\\",
        Format::Html => b"</a>",
    });
}

fn write_char(out: &mut Vec<u8>, cp: char, emit: Format) {
    if emit == Format::Html {
        html_char(out, cp);
    } else {
        out.extend_from_slice(cp.encode_utf8(&mut [0; 4]).as_bytes());
    }
}

fn html_char(out: &mut Vec<u8>, cp: char) {
    out.extend_from_slice(match cp {
        '<' => b"&lt;",
        '>' => b"&gt;",
        '&' => b"&amp;",
        '"' => b"&quot;",
        '\'' => b"&#39;",
        cp if cp.is_ascii() => {
            out.push(cp as u8);
            return;
        }
        cp => {
            out.extend_from_slice(format!("&#{};", u32::from(cp)).as_bytes());
            return;
        }
    });
}

fn style_close(out: &mut Vec<u8>, emit: Format) {
    out.extend_from_slice(match emit {
        Format::Plain => b"",
        Format::Vt => b"\x1b[0m",
        Format::Html => b"</div>",
    });
}

fn style_open(out: &mut Vec<u8>, mut style: Style, emit: Format, palette: Option<&[[u8; 3]; 256]>) {
    if let Some(palette) = palette {
        for color in [
            &mut style.foreground,
            &mut style.background,
            &mut style.underline_color,
        ] {
            if let Color::Indexed(index) = *color {
                let [r, g, b] = palette[usize::from(index)];
                *color = Color::Rgb(r, g, b);
            }
        }
    }
    let underline = match style.underline {
        Underline::None => 0,
        Underline::Single => 1,
        Underline::Double => 2,
        Underline::Curly => 3,
        Underline::Dotted => 4,
        Underline::Dashed => 5,
    };
    if emit == Format::Vt {
        out.extend_from_slice(b"\x1b[0m");
        for (enabled, code) in [
            (style.bold, 1),
            (style.faint, 2),
            (style.italic, 3),
            (style.blink, 5),
            (style.inverse, 7),
            (style.invisible, 8),
            (style.strikethrough, 9),
            (style.overline, 53),
        ] {
            if enabled {
                out.extend_from_slice(format!("\x1b[{code}m").as_bytes());
            }
        }
        if underline == 1 {
            out.extend_from_slice(b"\x1b[4m");
        } else if underline > 1 {
            out.extend_from_slice(format!("\x1b[4:{underline}m").as_bytes());
        }
        for (prefix, color) in [
            (38, style.foreground),
            (48, style.background),
            (58, style.underline_color),
        ] {
            let sequence = match color {
                Color::Default => continue,
                Color::Indexed(index) => format!("\x1b[{prefix};5;{index}m"),
                Color::Rgb(r, g, b) => format!("\x1b[{prefix};2;{r};{g};{b}m"),
            };
            out.extend_from_slice(sequence.as_bytes());
        }
    } else if emit == Format::Html {
        out.extend_from_slice(b"<div style=\"display: inline;");
        for (property, color) in [
            ("color", style.foreground),
            ("background-color", style.background),
            ("text-decoration-color", style.underline_color),
        ] {
            let value = match color {
                Color::Default => continue,
                Color::Indexed(index) => format!("{property}: var(--vt-palette-{index});"),
                Color::Rgb(r, g, b) => format!("{property}: rgb({r}, {g}, {b});"),
            };
            out.extend_from_slice(value.as_bytes());
        }
        if underline != 0 || style.strikethrough || style.overline || style.blink {
            out.extend_from_slice(b"text-decoration-line:");
            for (enabled, text) in [
                (underline != 0, " underline"),
                (style.strikethrough, " line-through"),
                (style.overline, " overline"),
                (style.blink, " blink"),
            ] {
                if enabled {
                    out.extend_from_slice(text.as_bytes());
                }
            }
            out.push(b';');
        }
        if underline != 0 {
            out.extend_from_slice(
                format!(
                    "text-decoration-style: {};",
                    ["", "solid", "double", "wavy", "dotted", "dashed"][underline]
                )
                .as_bytes(),
            );
        }
        for (enabled, text) in [
            (style.bold, "font-weight: bold;"),
            (style.italic, "font-style: italic;"),
            (style.faint, "opacity: 0.5;"),
            (style.invisible, "visibility: hidden;"),
            (style.inverse, "filter: invert(100%);"),
        ] {
            if enabled {
                out.extend_from_slice(text.as_bytes());
            }
        }
        out.extend_from_slice(b"\">");
    }
}
