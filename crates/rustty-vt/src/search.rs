//! Literal terminal search and regex matching with byte-to-cell coordinates.
use crate::{GridPoint, PageCapacity, Row, Screen};
use regex::Regex;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::LazyLock;

mod terminal;
pub use terminal::{Direction, SelectScroll, Status, TerminalSearch, Tick};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    pub start: GridPoint,
    pub end: GridPoint,
    pub text: String,
}

/// Inclusive cell endpoints of a literal byte match.
///
/// Each endpoint maps the corresponding matched byte, including matches inside
/// a UTF-8 encoding. Native whitespace coordinates are preserved as returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiteralMatch {
    pub start: GridPoint,
    pub end: GridPoint,
}

/// Cached literal matches on the pages covering the viewport.
///
/// Feed while the screen is safe to read, then read the owned matches without
/// accessing the terminal. Matches can extend beyond visible rows because the
/// native search formats whole pages and includes soft-wrapped overlap.
#[derive(Default)]
pub struct ViewportSearch {
    needle: Vec<u8>,
    list_identity: Option<u64>,
    fingerprint: Vec<(u64, u64, PageCapacity)>,
    matches: Vec<LiteralMatch>,
}

impl ViewportSearch {
    pub fn new(needle: &[u8]) -> Self {
        Self {
            needle: needle.to_vec(),
            ..Self::default()
        }
    }

    pub fn needle(&self) -> &[u8] {
        &self.needle
    }

    /// Replace the needle, clearing cached results until the next feed. An
    /// ASCII-case-equivalent needle preserves both results and original bytes.
    /// An empty needle leaves the search idle. Returns whether it changed.
    pub fn set_needle(&mut self, needle: &[u8]) -> bool {
        if self.needle.eq_ignore_ascii_case(needle) {
            return false;
        }
        self.needle.clear();
        self.needle.extend_from_slice(needle);
        self.reset();
        true
    }

    /// Clear the cache while retaining the needle; the next feed re-searches.
    pub fn reset(&mut self) {
        self.list_identity = None;
        self.fingerprint.clear();
        self.matches.clear();
    }

    /// Owned endpoints from the last feed. Feed again after layout changes
    /// before resolving these points against a live screen.
    pub fn matches(&self) -> &[LiteralMatch] {
        &self.matches
    }

    /// Refresh the viewport cache. Pass true when the active area may have
    /// changed, or when the caller does not track such changes. A historical
    /// viewport is searched again only when its covering pages change.
    /// Returns whether the cache was refreshed.
    pub fn feed(&mut self, screen: &Screen, active_dirty: bool) -> bool {
        if self.needle.is_empty() {
            return false;
        }
        let pages = &screen.pages;
        let top = screen.history_len().saturating_sub(screen.viewport_offset);
        let first = pages.page_index(top);
        let last = pages.page_index(top + screen.height() - 1);
        let entries = || {
            pages
                .pages
                .range(first..=last)
                .map(|page| (page.serial, page.layout_generation, page.capacity))
        };
        let unchanged = self.list_identity == Some(pages.identity())
            && self.fingerprint.iter().copied().eq(entries());
        if unchanged {
            let active_first = pages.page_index(screen.history_len());
            let active_last = pages.pages.len() - 1;
            if !active_dirty
                || !((first..=last).contains(&active_first)
                    || (first..=last).contains(&active_last))
            {
                return false;
            }
        }
        self.list_identity = Some(pages.identity());
        self.fingerprint.clear();
        self.fingerprint.extend(entries());

        let first_row: usize = pages
            .pages
            .iter()
            .take(first)
            .map(|page| usize::from(page.rows))
            .sum();
        let row = |y: usize| screen.physical_row(y);
        let row_count = |index: usize| usize::from(pages.pages[index].rows);
        let wrapped = |index: usize, _start: usize| {
            pages.pages[index].headers[row_count(index) - 1].has(crate::packed::RowHeader::WRAPPED)
        };
        let page_text = |index: usize, start: usize| {
            literal_text(
                screen,
                &(start..start + row_count(index))
                    .map(row)
                    .collect::<Vec<_>>(),
            )
        };
        let overlap = self.needle.len() - 1;
        let mut window = Line::default();
        let mut added = 0;
        let mut offset = first_row;
        // Native appends preceding wrapped pages in reverse physical order.
        for index in (0..first).rev() {
            offset -= row_count(index);
            if !wrapped(index, offset) {
                break;
            }
            let text = page_text(index, offset);
            added += text.text.len();
            window.append(&text);
            if added >= overlap {
                break;
            }
        }
        offset = first_row;
        for index in first..=last {
            window.append(&page_text(index, offset));
            offset += row_count(index);
        }
        if row(offset - 1).wrapped {
            added = 0;
            for index in last + 1..pages.pages.len() {
                let text = page_text(index, offset);
                added += text.text.len();
                window.append(&text);
                if added >= overlap || !wrapped(index, offset) {
                    break;
                }
                offset += row_count(index);
            }
        }
        self.matches = window.literal_matches(&self.needle);
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub start: GridPoint,
    pub end: GridPoint,
    pub uri: String,
}

/// A keyboard hint with inclusive, viewport-clipped cell endpoints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkHint {
    /// Copy this target verbatim, retaining diagnostic line and column numbers.
    pub link: Link,
    /// Open this target with the normal link safety checks. Diagnostic locations
    /// open the file; the platform opener does not navigate to a line or column.
    pub open_target: String,
}

#[derive(Default)]
struct Line {
    text: String,
    offsets: Vec<(usize, usize, GridPoint)>,
}

impl Line {
    fn append(&mut self, other: &Self) {
        let offset = self.text.len();
        self.text.push_str(&other.text);
        self.offsets.extend(
            other
                .offsets
                .iter()
                .map(|&(start, end, point)| (start + offset, end + offset, point)),
        );
    }

    fn push(&mut self, text: &str, point: GridPoint) {
        let start = self.text.len();
        self.text.push_str(text);
        self.offsets.push((start, self.text.len(), point));
    }

    fn cells(&self, range: Range<usize>) -> Option<(GridPoint, GridPoint)> {
        let start = self
            .offsets
            .partition_point(|&(_, end, _)| end <= range.start);
        let end = self
            .offsets
            .partition_point(|&(start, _, _)| start < range.end)
            .checked_sub(1)?;
        Some((self.offsets.get(start)?.2, self.offsets.get(end)?.2))
    }
    fn matches(&self, regex: &Regex) -> Vec<Match> {
        regex
            .find_iter(&self.text)
            .filter(|m| !m.is_empty())
            .filter_map(|m| {
                let (start, end) = self.cells(m.range())?;
                Some(Match {
                    start,
                    end,
                    text: m.as_str().to_owned(),
                })
            })
            .collect()
    }

    fn literal_matches(&self, needle: &[u8]) -> Vec<LiteralMatch> {
        self.text
            .as_bytes()
            .windows(needle.len())
            .enumerate()
            .filter(|(_, bytes)| bytes.eq_ignore_ascii_case(needle))
            .filter_map(|(offset, _)| {
                let (start, end) = self.cells(offset..offset + needle.len())?;
                Some(LiteralMatch { start, end })
            })
            .collect()
    }
}

impl Link {
    pub fn contains(&self, screen: &Screen, point: GridPoint) -> bool {
        self.contains_in(screen.all_rows(), point)
    }

    fn contains_in<'a>(
        &self,
        rows: impl Iterator<Item = Row<'a>> + Clone,
        point: GridPoint,
    ) -> bool {
        let position = |point: GridPoint| {
            rows.clone().enumerate().find_map(|(index, row)| {
                (row.id == point.row && point.col < row.cells.len())
                    .then(|| (index, row.cell_span(point.col).start))
            })
        };
        match (position(self.start), position(self.end), position(point)) {
            (Some(start), Some(end), Some(point)) => start <= point && point <= end,
            _ => false,
        }
    }
}

fn logical_lines<'a>(rows: impl Iterator<Item = Row<'a>>) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut line = Line {
        text: String::new(),
        offsets: Vec::new(),
    };
    for row in rows {
        let used = if row.wrapped {
            row.cells.len()
        } else {
            row.used()
        };
        for (col, cell) in row.cells.iter().enumerate().take(used) {
            if cell.width() == 0 || row.cell_span(col).start != col || cell.spacer_head() {
                continue;
            }
            let start = line.text.len();
            if cell.codepoint().is_none() {
                line.text.push(' ');
            } else {
                line.text.push_str(&row.text(col));
            }
            line.offsets
                .push((start, line.text.len(), GridPoint { row: row.id, col }));
        }
        if !row.wrapped {
            lines.push(line);
            line = Line {
                text: String::new(),
                offsets: Vec::new(),
            };
        }
    }
    if !line.text.is_empty() {
        lines.push(line);
    }
    lines
}

/// Plain, trimmed, unwrapped text and point mapping used by native search.
/// Regex links deliberately use logical_lines instead: their whitespace and
/// hard-line boundaries are part of the regex matching contract.
fn literal_text(screen: &Screen, rows: &[Row<'_>]) -> Line {
    let mut line = Line::default();
    let Some(first) = rows.first() else {
        return line;
    };
    let mut last = (0, 0);
    let mut blank_rows = 0;
    let mut blank_cells = 0;
    for (y, row) in rows.iter().enumerate() {
        if row.cells.iter().all(|cell| cell.codepoint().is_none()) {
            blank_rows += 1;
            continue;
        }
        let prior = last;
        for offset in 0..blank_rows {
            let (y, col) = if offset == 0 {
                prior
            } else {
                (prior.0 + offset, 0)
            };
            line.push(
                "\n",
                GridPoint {
                    row: rows[y].id,
                    col,
                },
            );
            last = (y, col);
        }
        blank_rows = usize::from(!row.wrapped);
        if !row.wrap_continuation {
            blank_cells = 0;
        }
        for (col, cell) in row.cells.iter().enumerate() {
            let span = row.cell_span(col);
            if cell.width() == 0 || span.start != col || cell.spacer_head() {
                continue;
            }
            if !span.explicit && (cell.codepoint().is_none() || cell.codepoint() == Some(' ')) {
                blank_cells += 1;
                continue;
            }
            // PageFormatter.appendBlankPoints walks backwards from the next
            // written cell. Keep its order, even for adjacent spaces and wraps.
            let mut blank = (y, col);
            for _ in 0..blank_cells {
                if blank.1 > 0 {
                    blank.1 -= 1;
                } else if blank.0 > 0 {
                    blank.0 -= 1;
                    blank.1 = rows[blank.0].cells.len() - 1;
                }
                line.push(
                    " ",
                    GridPoint {
                        row: rows[blank.0].id,
                        col: blank.1,
                    },
                );
            }
            blank_cells = 0;
            line.push(&screen.cell_text(row, col), GridPoint { row: row.id, col });
            last = (y, col);
        }
    }
    // SlidingWindow terminates a nonwrapped page with one newline, mapped to
    // the final emitted byte; trailing blank rows and spaces are not flushed.
    if rows.last().is_some_and(|row| !row.wrapped) {
        let point = line.offsets.last().map_or(
            GridPoint {
                row: first.id,
                col: 0,
            },
            |entry| entry.2,
        );
        line.push("\n", point);
    }
    line
}

impl Screen {
    /// Matches in terminal search order, from newest (bottom/right) to oldest.
    pub fn search(&self, regex: &Regex) -> Vec<Match> {
        let mut matches: Vec<_> = logical_lines(self.all_rows())
            .into_iter()
            .flat_map(|line| line.matches(regex))
            .collect();
        matches.reverse();
        matches
    }

    /// Literal, ASCII-case-insensitive search in native page traversal order.
    ///
    /// Matches may overlap or span soft wraps and hard newlines. Empty needles
    /// produce no matches; arbitrary byte needles need not be valid UTF-8.
    /// Each physical page is trimmed separately. Active and history searches
    /// preserve their native overlap, including repeated matches and endpoints
    /// that cross pages in reverse physical order.
    pub fn search_literal(&self, needle: &[u8]) -> Vec<LiteralMatch> {
        if needle.is_empty() {
            return Vec::new();
        }
        let rows: Vec<_> = self.all_rows().collect();
        let row_positions: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id, index))
            .collect();
        let mut pages = Vec::with_capacity(self.pages.pages.len());
        let mut start = 0;
        let mut boundary = (0, 0);
        for (index, page) in self.pages.pages.iter().enumerate() {
            let end = start + usize::from(page.rows);
            if start <= self.history_len() && end > self.history_len() {
                boundary = (index, start);
            }
            pages.push((literal_text(self, &rows[start..end]), rows[end - 1].wrapped));
            start = end;
        }

        // Native ActiveSearch appends newest pages first but formats/searches
        // each one forward. Reversing results is a separate final operation.
        let mut active = Line::default();
        for (page, _) in pages[boundary.0..].iter().rev() {
            active.append(page);
        }
        for (page, wrapped) in pages[..boundary.0].iter().rev() {
            if !wrapped {
                break;
            }
            active.append(page);
            if page.text.len() >= needle.len() - 1 {
                break;
            }
        }
        let mut matches = active.literal_matches(needle);
        if self.limits.bytes == Some(0) {
            // Native removes only a leading prefix before reversing. Later
            // historical matches from a boundary page can remain after ED22.
            let prefix = matches
                .iter()
                .take_while(|found| {
                    (row_positions[&found.end.row], found.end.col) <= (self.history_len(), 0)
                })
                .count();
            matches.drain(..prefix);
            matches.reverse();
            return matches;
        }
        matches.reverse();
        if boundary.0 == 0 {
            return matches;
        }

        // Reversing this forward sequence's results is equivalent to native
        // history's reversed bytes and reversed needle, including UTF-8 parts.
        let mut history = Line::default();
        for (page, _) in &pages[..=boundary.0] {
            history.append(page);
        }
        matches.extend(
            history
                .literal_matches(needle)
                .into_iter()
                .rev()
                .filter(|found| row_positions[&found.start.row] < boundary.1),
        );
        matches
    }
}

/// Compile once at config load; cached results are scoped to logical-line text.
pub struct LinkMatcher {
    patterns: Vec<Regex>,
    trim_paths: bool,
    cache: HashMap<u64, (String, Vec<Range<usize>>)>,
}

impl LinkMatcher {
    pub fn new(patterns: impl IntoIterator<Item = String>) -> Result<Self, regex::Error> {
        Ok(Self {
            patterns: patterns
                .into_iter()
                .map(|p| Regex::new(&p))
                .collect::<Result<_, _>>()?,
            trim_paths: false,
            cache: HashMap::new(),
        })
    }
    pub fn links(&mut self, screen: &Screen) -> Vec<Link> {
        self.links_in_rows(screen.all_rows())
    }

    /// Visible links and diagnostic paths in physical screen order.
    ///
    /// Reads only visible rows and up to 64K cells of wrapped context at each
    /// edge, avoiding a scan or decompression of unrelated scrollback. Inferred
    /// links on an incomplete logical line are omitted rather than opening a
    /// truncated target; visible OSC 8 links remain available.
    pub fn viewport_hints(&mut self, screen: &Screen) -> Vec<LinkHint> {
        const EDGE_CELLS: usize = 64 * 1024;
        static DIAGNOSTICS: LazyLock<Regex> = LazyLock::new(|| {
            // shortcut: paths stop at spaces; quoted/escaped paths need a parser.
            Regex::new(concat!(
                r"(?P<path>(?:[A-Za-z]:[\\/]|\\\\|~?/|\.{1,2}[\\/])?",
                r"[\w.@%+~=-]*[\w@%+~=-](?:[\\/][\w.@%+~=-]*[\w@%+~=-])*)",
                r"(?P<location>:[0-9]+(?::[0-9]+)?)?",
            ))
            .unwrap()
        });
        let top = screen.history_len().saturating_sub(screen.viewport_offset);
        let bottom = top + screen.height();
        let total = screen.history_len() + screen.height();
        let metadata = |y| {
            let (page, row) = screen.pages.page_at(y);
            (page.headers[row], usize::from(page.columns))
        };
        let wrapped = |y| metadata(y).0.has(crate::packed::RowHeader::WRAPPED);
        let mut start = top;
        let mut remaining = EDGE_CELLS;
        while start > 0 && wrapped(start - 1) {
            let width = metadata(start - 1).1;
            if width > remaining {
                break;
            }
            remaining -= width;
            start -= 1;
        }
        let mut end = bottom;
        remaining = EDGE_CELLS;
        while end < total && wrapped(end - 1) {
            let width = metadata(end).1;
            if width > remaining {
                break;
            }
            remaining -= width;
            end += 1;
        }
        let rows: Vec<_> = (start..end).map(|y| screen.physical_row(y)).collect();
        let positions: HashMap<_, _> = rows
            .iter()
            .enumerate()
            .map(|(index, row)| (row.id, index))
            .collect();
        let mut complete = 0..rows.len();
        if (start > 0 && wrapped(start - 1)) || rows[0].wrap_continuation {
            while complete.start < complete.end {
                let row = rows[complete.start];
                complete.start += 1;
                if !row.wrapped {
                    break;
                }
            }
        }
        if rows.last().is_some_and(|row| row.wrapped) {
            while complete.end > complete.start {
                complete.end -= 1;
                if complete.end == 0 || !rows[complete.end - 1].wrapped {
                    break;
                }
            }
        }
        let explicit = |link: &Link| {
            rows[positions[&link.start.row]]
                .hyperlink(link.start.col)
                .is_some()
        };
        let overlap = |a: &Link, b: &Link| {
            (positions[&a.start.row], a.start.col) <= (positions[&b.end.row], b.end.col)
                && (positions[&b.start.row], b.start.col) <= (positions[&a.end.row], a.end.col)
        };
        let mut hints: Vec<_> = self
            .links_in_rows(rows.iter().copied())
            .into_iter()
            .filter(|link| {
                explicit(link)
                    || (complete.contains(&positions[&link.start.row])
                        && complete.contains(&positions[&link.end.row]))
            })
            .map(|link| LinkHint {
                open_target: link.uri.clone(),
                link,
            })
            .collect();
        for line in logical_lines(rows[complete].iter().copied()) {
            for found in DIAGNOSTICS.captures_iter(&line.text) {
                let target = found.get(0).unwrap();
                let path = &found["path"];
                let location = found.name("location").is_some();
                let windows = path.contains('\\')
                    || (path.as_bytes().get(1) == Some(&b':') && path.contains('/'));
                let filename = path.rsplit(['/', '\\']).next().unwrap();
                let has_extension = filename
                    .rsplit_once('.')
                    .is_some_and(|(name, extension)| !name.is_empty() && !extension.is_empty());
                if !(windows || (location && (path.contains('/') || has_extension)))
                    || line.text[target.end()..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                {
                    continue;
                }
                let Some((start, end)) = line.cells(target.range()) else {
                    continue;
                };
                let link = Link {
                    start,
                    end,
                    uri: target.as_str().to_owned(),
                };
                if hints.iter().any(|hint| {
                    overlap(&link, &hint.link)
                        && (explicit(&hint.link) || hint.link.uri.contains("://"))
                }) {
                    continue;
                }
                hints.retain(|hint| !overlap(&link, &hint.link));
                hints.push(LinkHint {
                    link,
                    open_target: path.to_owned(),
                });
            }
        }
        hints.retain_mut(|hint| {
            let first = positions[&hint.link.start.row];
            let last = positions[&hint.link.end.row];
            let mut visible_first = first.max(top - start);
            let visible_last = last.min(bottom - start - 1);
            let mut col = if visible_first == first {
                hint.link.start.col
            } else {
                0
            };
            if visible_first > visible_last {
                return false;
            }
            if col >= rows[visible_first].cells.len().min(screen.columns) {
                visible_first += 1;
                col = 0;
            }
            if visible_first > visible_last {
                return false;
            }
            hint.link.start = GridPoint {
                row: rows[visible_first].id,
                col,
            };
            hint.link.end = GridPoint {
                row: rows[visible_last].id,
                col: (if visible_last == last {
                    hint.link.end.col
                } else {
                    usize::MAX
                })
                .min(rows[visible_last].cells.len().min(screen.columns) - 1),
            };
            true
        });
        hints.sort_by_key(|hint| {
            (
                positions[&hint.link.start.row],
                hint.link.start.col,
                positions[&hint.link.end.row],
                hint.link.end.col,
            )
        });
        // Multiple targets inside one atomic span share a label position.
        hints.dedup_by(|a, b| a.link.start == b.link.start && a.link.end == b.link.end);
        hints
    }

    /// Match only the clicked logical line, including wraps beyond the viewport.
    pub fn link_at(&mut self, screen: &Screen, point: GridPoint) -> Option<Link> {
        let clicked = screen
            .all_rows()
            .rposition(|row| row.id == point.row && point.col < row.cells.len())?;
        let mut start = clicked;
        while start > 0 && screen.physical_row(start - 1).wrapped {
            start -= 1;
        }
        let mut end = clicked + 1;
        let total = screen.history_len() + screen.height();
        while end < total && screen.physical_row(end - 1).wrapped {
            end += 1;
        }
        let rows: Vec<_> = (start..end).map(|y| screen.physical_row(y)).collect();
        self.links_in_rows(rows.iter().copied())
            .into_iter()
            .find(|link| link.contains_in(rows.iter().copied(), point))
    }

    fn links_in_rows<'a>(&mut self, rows: impl Iterator<Item = Row<'a>> + Clone) -> Vec<Link> {
        let mut result = Vec::new();
        let mut present = HashSet::new();
        for line in logical_lines(rows.clone()) {
            let Some(&(_, _, first)) = line.offsets.first() else {
                continue;
            };
            present.insert(first.row);
            let links = self
                .cache
                .entry(first.row)
                .or_insert_with(|| (String::new(), Vec::new()));
            let changed = links.0 != line.text;
            if changed {
                links.1 = self
                    .patterns
                    .iter()
                    .flat_map(|pattern| pattern.find_iter(&line.text))
                    .filter_map(|m| {
                        let mut text = m.as_str();
                        if self.trim_paths && !text.contains("://") {
                            text = text.trim_end_matches('?');
                            if !text.ends_with("/.") && !text.ends_with("/..") {
                                text = text.trim_end_matches(['.', '?']);
                            }
                            if matches!(text, "/" | "~/" | "./" | "../") {
                                return None;
                            }
                        }
                        (!text.is_empty()).then_some(m.start()..m.start() + text.len())
                    })
                    .collect();
            }
            // Text can stay identical while reflow or wide-cell edits change
            // its cell mapping. Cache regex offsets, then project current cells.
            result.extend(links.1.iter().filter_map(|range| {
                let (start, end) = line.cells(range.clone())?;
                Some(Link {
                    start,
                    end,
                    uri: line.text[range.clone()].to_owned(),
                })
            }));
            if changed {
                links.0 = line.text;
            }
        }
        self.cache.retain(|id, _| present.contains(id));
        // Explicit OSC 8 links take precedence over regex matches on those cells.
        let row_indices: HashMap<_, _> = rows
            .clone()
            .enumerate()
            .map(|(index, row)| (row.id, index))
            .collect();
        for row in rows {
            let mut col = 0;
            while col < row.cells.len() {
                let Some(link) = row.hyperlink(col) else {
                    col += 1;
                    continue;
                };
                let start = col;
                while col + 1 < row.cells.len()
                    && row.hyperlink(col + 1).map(|link| &link.uri) == Some(&link.uri)
                {
                    col += 1;
                }
                let end = col;
                result.retain(|link| {
                    let first = (row_indices[&link.start.row], link.start.col);
                    let last = (row_indices[&link.end.row], link.end.col);
                    let row = row_indices[&row.id];
                    last < (row, start) || first > (row, end)
                });
                result.push(Link {
                    start: GridPoint {
                        row: row.id,
                        col: start,
                    },
                    end: GridPoint {
                        row: row.id,
                        col: end,
                    },
                    uri: link.uri.clone(),
                });
                col += 1;
            }
        }
        result
    }
}

impl Default for LinkMatcher {
    fn default() -> Self {
        // Keep URLs and paths in one regex so URL paths aren't separate links.
        // ponytail: paths stop at spaces; quoted/escaped spaces need a path parser.
        let mut matcher = Self::new([concat!(
            r#"(?i)(?-u:\b)(?:https?|ftp|file|mailto|ssh)://[^\s<>\x00-\x1f\x7f\"']+"#,
            r"|\b{start-half}(?:~?/|\.{1,2}/|[\w.-]+/)[\w./~@%+?#=-]+",
        )
        .to_owned()])
        .unwrap();
        matcher.trim_paths = true;
        matcher
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Terminal;
    #[test]
    fn viewport_cache_is_owned_and_needle_changes_restart_it() {
        let mut terminal = Terminal::new(20, 3, 100);
        terminal.feed(b"cat CAT cat");
        let mut search = ViewportSearch::new(b"cat");
        assert!(search.matches().is_empty());
        assert!(search.feed(terminal.screen(), false));
        let original = search.matches().to_vec();
        assert_eq!(original.len(), 3);
        assert!(!search.feed(terminal.screen(), false));
        assert!(!search.set_needle(b"CAT"));
        assert_eq!(search.needle(), b"cat");
        terminal.feed(b"\x1b[Hdog");
        assert_eq!(search.matches(), original);
        assert!(!search.feed(terminal.screen(), false));
        assert_eq!(search.matches(), original);
        assert!(search.feed(terminal.screen(), true));
        assert_eq!(search.matches().len(), 2);
        search.reset();
        assert!(search.matches().is_empty());
        assert_eq!(search.needle(), b"cat");
        assert!(search.feed(terminal.screen(), false));
        assert!(search.set_needle(b"dog"));
        assert!(search.matches().is_empty());
        assert!(search.feed(terminal.screen(), false));
        assert_eq!(search.matches().len(), 1);
        assert!(search.set_needle(b""));
        assert!(!search.feed(terminal.screen(), true));
        assert!(search.matches().is_empty());
    }

    #[test]
    fn viewport_cache_distinguishes_replaced_and_cloned_page_lists() {
        let mut terminal = Terminal::new(8, 3, 100);
        terminal.feed(b"AA");
        let mut search = ViewportSearch::new(b"A");
        assert!(search.feed(terminal.screen(), false));
        let copy = terminal.screen().clone();
        assert_ne!(copy.pages.identity(), terminal.screen().pages.identity());
        assert!(search.feed(&copy, false));
        let restored: Screen = serde_json::from_slice(&serde_json::to_vec(&copy).unwrap()).unwrap();
        assert_ne!(copy.pages.identity(), restored.pages.identity());
        assert!(search.feed(&restored, false));
        assert!(search.feed(terminal.screen(), false));
        terminal.reset();
        assert!(search.feed(terminal.screen(), false));
        assert!(search.matches().is_empty());
        terminal.feed(b"A\x1b[?47h");
        assert!(search.feed(terminal.screen(), false));
        assert!(search.matches().is_empty());
        terminal.feed(b"\x1b[?47l");
        assert!(search.feed(terminal.screen(), false));
        assert_eq!(search.matches().len(), 1);
    }

    #[test]
    fn viewport_dirty_tracking_observes_page_layout_changes() {
        let mut terminal = Terminal::new(8, 4, 100);
        terminal.feed(b"A B\r\nC A\r\nA D\r\nE A");
        let mut search = ViewportSearch::new(b"A");
        search.feed(terminal.screen(), true);
        terminal.feed(b"\x1b[2;1H\x1b[M");
        assert!(search.feed(terminal.screen(), false));
        assert_eq!(search.matches().len(), 3);
        // Moving within a page changes which rows are visible, but native
        // searches the entire page and keeps its cached results.
        terminal.feed(b"\r\nA\r\nB\r\nC");
        search.feed(terminal.screen(), true);
        terminal.screen_mut().scroll_viewport(1);
        assert!(!search.feed(terminal.screen(), false));
    }

    #[test]
    fn search_starts_with_the_latest_match_including_history_and_soft_wraps() {
        let mut terminal = Terminal::new(8, 2, 100);
        terminal.feed(b"cat cat\r\ncatcatcat\r\ncat");
        let screen = terminal.screen();
        let matches = screen.search(&Regex::new("cat").unwrap());
        let points: Vec<_> = matches
            .iter()
            .map(|found| {
                let index = screen
                    .all_rows()
                    .position(|row| row.id == found.start.row)
                    .unwrap();
                (index, found.start.col)
            })
            .collect();
        assert_eq!(points, [(3, 0), (1, 6), (1, 3), (1, 0), (0, 4), (0, 0)]);
    }
    #[test]
    fn cached_links_follow_current_cells_and_explicit_links_across_wraps() {
        let mut terminal = Terminal::new(40, 3, 10);
        terminal.feed("界https://example.org".as_bytes());
        let mut matcher = LinkMatcher::default();
        let original = matcher.links(terminal.screen());
        assert_eq!(original[0].start.col, 2);
        let mut changed = terminal.screen().clone();
        // Same logical text and row identity, but a different leading-cell width.
        changed.cell_mut(0, 0).set_width(1);
        changed.shift_cells(0, 1..40, 1, false, crate::Color::Default);
        let moved = matcher.links(&changed);
        assert_eq!(moved[0].start.col, 1);
        assert_eq!(moved[0].end.col + 1, original[0].end.col);
        terminal = Terminal::new(10, 3, 10);
        terminal.feed(b"https://x.\x1b]8;;https://actual\x07org\x1b]8;;\x07");
        let links = matcher.links(terminal.screen());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].uri, "https://actual");
        assert!(links[0].contains(terminal.screen(), links[0].end));
    }

    #[test]
    fn point_links_match_exhaustive_links_across_wraps_edits_and_explicit_spans() {
        let mut terminal = Terminal::new(12, 2, 100);
        terminal.feed(
            concat!(
                "unrelated /other/path\r\n",
                "界 https://example.org/a?q=one#part tail\r\n",
                "see /tmp/long/directory/file.rs now\r\n",
                "https://x.\x1b]8;;https://actual\x07org\x1b]8;;\x07\r\n",
                "\x1b]8;id=one;https://same\x07A",
                "\x1b]8;id=two;https://same\x07B你\x1b]8;;\x07 tail",
            )
            .as_bytes(),
        );
        let mut matcher = LinkMatcher::default();
        let check = |matcher: &mut LinkMatcher, screen: &Screen| {
            let expected = LinkMatcher::default().links(screen);
            for row in screen.all_rows() {
                for col in 0..row.cells.len() {
                    let point = GridPoint { row: row.id, col };
                    assert_eq!(
                        matcher.link_at(screen, point).as_ref(),
                        expected.iter().find(|link| link.contains(screen, point)),
                        "at {point:?}",
                    );
                }
            }
            assert!(
                matcher
                    .link_at(
                        screen,
                        GridPoint {
                            row: u64::MAX,
                            col: 0
                        }
                    )
                    .is_none()
            );
            assert!(
                matcher
                    .link_at(
                        screen,
                        GridPoint {
                            row: screen.row(0).id,
                            col: usize::MAX
                        }
                    )
                    .is_none()
            );
        };
        check(&mut matcher, terminal.screen());
        terminal.resize(9, 3);
        check(&mut matcher, terminal.screen());
        terminal.feed(b"\r\nupdated /new/path\r\nhttps://updated.example");
        check(&mut matcher, terminal.screen());
    }

    #[test]
    fn point_links_only_cache_the_clicked_logical_line_with_large_history() {
        let mut terminal = Terminal::new(40, 2, 11_000);
        terminal.feed("old /unrelated/path\r\n".repeat(10_000).as_bytes());
        let path = "/tmp/a-directory/another-directory/third-directory/file.rs";
        terminal.feed(format!("see {path} now\r\nnext row").as_bytes());
        let screen = terminal.screen();
        assert!(screen.history_len() > 9_000);
        let point = GridPoint {
            row: screen.row(0).id,
            col: 5,
        };
        let mut matcher = LinkMatcher::default();
        let link = matcher.link_at(screen, point).unwrap();
        assert_eq!(link.uri, path);
        assert_ne!(link.start.row, point.row, "path starts above the viewport");
        assert_eq!(matcher.cache.len(), 1);
        assert_eq!(matcher.cache[&link.start.row].0, format!("see {path} now"));
    }

    #[test]
    fn viewport_hints_keep_diagnostics_separate_from_open_targets_and_urls() {
        let mut terminal = Terminal::new(200, 3, 100);
        terminal.feed(
            concat!(
                "main.rs:10:2 src/lib.rs:42 /tmp/mod.rs:9 ~/test.rs:3 ",
                "C:\\src\\main.rs:12:4 src\\other.rs:8 C:/work/test.rs:5 ",
                "https://example.org:8080/path.rs:12 error:10 plain.rs\r\n",
                "\\\\server\\share\\log.txt C:\\src\\plain.rs ",
                "\x1b]8;;custom:123\x07main.rs:99\x1b]8;;\x07"
            )
            .as_bytes(),
        );
        let hints = LinkMatcher::default().viewport_hints(terminal.screen());
        assert_eq!(
            hints
                .iter()
                .map(|hint| (hint.link.uri.as_str(), hint.open_target.as_str()))
                .collect::<Vec<_>>(),
            vec![
                ("main.rs:10:2", "main.rs"),
                ("src/lib.rs:42", "src/lib.rs"),
                ("/tmp/mod.rs:9", "/tmp/mod.rs"),
                ("~/test.rs:3", "~/test.rs"),
                ("C:\\src\\main.rs:12:4", "C:\\src\\main.rs"),
                ("src\\other.rs:8", "src\\other.rs"),
                ("C:/work/test.rs:5", "C:/work/test.rs"),
                (
                    "https://example.org:8080/path.rs:12",
                    "https://example.org:8080/path.rs:12"
                ),
                ("\\\\server\\share\\log.txt", "\\\\server\\share\\log.txt"),
                ("C:\\src\\plain.rs", "C:\\src\\plain.rs"),
                ("custom:123", "custom:123"),
            ],
        );
        // Hints must not expand the existing mouse-link behavior.
        assert!(
            !LinkMatcher::default()
                .links(terminal.screen())
                .iter()
                .any(|link| link.uri == "main.rs:10:2")
        );
    }

    #[test]
    fn viewport_hints_clip_wrapped_edges_and_preserve_complete_targets() {
        let mut terminal = Terminal::new(10, 2, 100);
        let target = "https://example.org/quite/a/long/path";
        terminal.feed(format!("{target}\r\nlast row").as_bytes());
        terminal.screen_mut().scroll_viewport(2);
        let screen = terminal.screen();
        let top = screen.history_len() - screen.viewport_offset;
        let hints = LinkMatcher::default().viewport_hints(screen);
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].link.uri, target);
        assert_eq!(hints[0].open_target, target);
        assert_eq!(
            hints[0].link.start,
            GridPoint {
                row: screen.physical_row(top).id,
                col: 0
            }
        );
        assert_eq!(
            hints[0].link.end,
            GridPoint {
                row: screen.physical_row(top + 1).id,
                col: 9
            }
        );
    }

    #[test]
    fn viewport_hints_sort_physical_rows_and_deduplicate_only_repeated_spans() {
        let mut terminal = Terminal::new(40, 3, 100);
        terminal.feed(b"https://one https://one\r\nhttps://two\r\nhttps://three");
        terminal.screen_mut().pages.pages[0].row_ids[..3].copy_from_slice(&[90, 4, 25]);
        let pattern = r"https://\w+".to_owned();
        let hints = LinkMatcher::new([pattern.clone(), pattern])
            .unwrap()
            .viewport_hints(terminal.screen());
        assert_eq!(
            hints
                .iter()
                .map(|hint| hint.link.start.row)
                .collect::<Vec<_>>(),
            [90, 90, 4, 25]
        );
        assert_eq!(
            hints
                .iter()
                .map(|hint| hint.link.uri.as_str())
                .collect::<Vec<_>>(),
            ["https://one", "https://one", "https://two", "https://three"]
        );
    }

    #[test]
    fn viewport_hints_leave_unrelated_compressed_history_cold() {
        let mut terminal = Terminal::new(80, 2, 11_000);
        terminal.feed("old /unrelated/path\r\n".repeat(10_000).as_bytes());
        terminal.feed(b"main.rs:42\r\nhttps://example.org");
        let warm_bytes = terminal.screen().owned_bytes();
        terminal.set_scrollback_compression(true);
        while terminal.compress_scrollback_step() {}
        let cold_bytes = terminal.screen().owned_bytes();
        assert!(cold_bytes < warm_bytes);
        let mut matcher = LinkMatcher::default();
        let hints = matcher.viewport_hints(terminal.screen());
        assert_eq!(hints.len(), 2);
        assert_eq!(terminal.screen().owned_bytes(), cold_bytes);
        assert_eq!(matcher.cache.len(), 2);
    }

    #[test]
    fn viewport_hints_skip_incomplete_wrapped_targets_but_keep_visible_osc8() {
        let mut terminal = Terminal::new(1000, 2, 1000);
        terminal.feed(b"\x1b]8;;https://first:456\x07first\x1b]8;;\x07 main.rs:8 ");
        terminal.feed(format!("https://example.org{}", "/a".repeat(70_000)).as_bytes());
        terminal.feed(b" main.rs:9 \x1b]8;;https://actual:123\x07visible\x1b]8;;\x07");
        let hints = LinkMatcher::default().viewport_hints(terminal.screen());
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].link.uri, "https://actual:123");
        assert_eq!(hints[0].open_target, "https://actual:123");
        assert_eq!(hints[0].link.start.row, terminal.screen().row(1).id);
        terminal.screen_mut().scroll_viewport(isize::MAX);
        let hints = LinkMatcher::default().viewport_hints(terminal.screen());
        assert_eq!(hints.len(), 1);
        assert_eq!(hints[0].link.uri, "https://first:456");
        assert_eq!(hints[0].open_target, "https://first:456");
        assert_eq!(
            hints[0].link.start.row,
            terminal.screen().physical_row(0).id
        );
    }

    #[test]
    fn file_path_links_match_build_output_across_soft_wraps() {
        let absolute = "/Users/byron/dev/github.com/zed-industries/zed/target/aarch64-apple-darwin/release-fast/Zed-aarch64.dmg";
        let relative = "target/aarch64-apple-darwin/release-fast/Zed-aarch64.dmg";
        let cases: &[(String, &[&str])] = &[
            (format!("created: {absolute}"), &[absolute]),
            (
                format!(
                    "Creating final DMG at {relative} using target/aarch64-apple-darwin/release-fast/dmg"
                ),
                &[relative, "target/aarch64-apple-darwin/release-fast/dmg"],
            ),
            (format!("created: ({absolute})."), &[absolute]),
            (
                "./Zed.dmg ../Zed.dmg ~/Downloads/Zed.dmg /Applications".into(),
                &[
                    "./Zed.dmg",
                    "../Zed.dmg",
                    "~/Downloads/Zed.dmg",
                    "/Applications",
                ],
            ),
            (
                "src/main.rs:42 https://example.org/Zed.dmg".into(),
                &["src/main.rs", "https://example.org/Zed.dmg"],
            ),
            ("created: Zed-aarch64.dmg".into(), &[]),
        ];
        for cols in [40, 200] {
            for (text, expected) in cases {
                let mut terminal = Terminal::new(cols, 8, 100);
                terminal.feed(text.as_bytes());
                let links = LinkMatcher::default().links(terminal.screen());
                assert_eq!(
                    links
                        .iter()
                        .map(|link| link.uri.as_str())
                        .collect::<Vec<_>>(),
                    *expected,
                    "{text:?} at {cols} columns",
                );
                for link in links {
                    terminal.screen_mut().selection = Some(crate::Selection {
                        start: link.start,
                        end: link.end,
                        rectangular: false,
                    });
                    assert_eq!(
                        terminal.screen().selection_text().as_deref(),
                        Some(link.uri.as_str())
                    );
                }
            }
        }
    }

    #[test]
    fn default_path_links_exclude_sentence_punctuation_and_keep_dot_segments() {
        let mut terminal = Terminal::new(19, 20, 10);
        for line in [
            "See /etc/hosts?",
            "Wrote ./out/report.pdf.",
            "Loading /usr/share/foo...",
            "Edit src/main.zig!",
            "see /etc/hosts; then reload",
            "cd ../../..",
            "ls ~/.",
            "ls /tmp/..?",
            "path /tmp/a?b",
            "url https://example.org/path?q=1?",
        ] {
            terminal.feed(line.as_bytes());
            terminal.feed(b"\r\n");
        }
        let screen = terminal.screen();
        let mut matcher = LinkMatcher::default();
        let links = matcher.links(screen);
        assert_eq!(
            links
                .iter()
                .map(|link| link.uri.as_str())
                .collect::<Vec<_>>(),
            [
                "/etc/hosts",
                "./out/report.pdf",
                "/usr/share/foo",
                "src/main.zig",
                "/etc/hosts",
                "../../..",
                "~/.",
                "/tmp/..",
                "/tmp/a?b",
                "https://example.org/path?q=1?"
            ]
        );
        let punctuation = screen.point(0, "See /etc/hosts".len()).unwrap();
        assert!(matcher.link_at(screen, punctuation).is_none());
        let mut custom = LinkMatcher::new([r"/etc/hosts\?".to_owned()]).unwrap();
        assert_eq!(
            custom.link_at(screen, punctuation).unwrap().uri,
            "/etc/hosts?"
        );
    }

    #[test]
    fn explicit_links_group_by_display_uri_across_distinct_ids_and_raw_bytes() {
        let mut terminal = Terminal::new(8, 1, 0);
        terminal.feed(
            b"\x1b]8;id=first;https://x/\xff\x07A\x1b]8;id=second;https://x/\xfe\x07B\x1b]8;;https://other\x07C\x1b]8;;\x07",
        );
        let links = LinkMatcher::default().links(terminal.screen());
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].uri, "https://x/\u{fffd}");
        assert_eq!((links[0].start.col, links[0].end.col), (0, 1));
        assert_eq!(links[1].uri, "https://other");
        assert_eq!((links[1].start.col, links[1].end.col), (2, 2));
    }

    #[test]
    fn matching_crosses_soft_wraps_and_keeps_cell_coordinates() {
        let mut t = Terminal::new(8, 4, 10);
        t.feed("界https://example.org".as_bytes());
        let mut matcher = LinkMatcher::default();
        let links = matcher.links(t.screen());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].uri, "https://example.org");
        assert_eq!(links[0].start.col, 2);
        let matches = t.screen().search(&Regex::new("example").unwrap());
        assert_eq!(matches.len(), 1);
        t.feed(b"\x1b[1;3Hno link ");
        assert!(matcher.links(t.screen()).is_empty());
        t.feed(b"\x1b[2J\x1b[H\x1b]8;;https://actual\x07example\x1b]8;;\x07");
        assert_eq!(matcher.links(t.screen())[0].uri, "https://actual");
    }
}
