//! Typed page storage. Row rotations move headers, leaving physical cell keys stable.
use std::{
    collections::HashMap,
    hash::{BuildHasher, BuildHasherDefault, Hasher},
    ops::Range,
    sync::Arc,
};

#[cfg(feature = "allocation-probe")]
use crate::allocation_probe::{Kind, Scope};
use serde::{Deserialize, Serialize};

use crate::{
    packed::{Cell, RowHeader},
    page_layout::PageCapacity,
    page_list::PageAllocationInfo,
    page_resources::{
        GraphemeAdmission, GraphemeAllocation, HyperlinkAdmission, HyperlinkFull, SetFull,
        StyleAdmission,
    },
    screen::{Color, HyperlinkData, RowView, SemanticContent, Style},
};

pub(crate) fn set_capacity_for_count(count: u64) -> u64 {
    if count == 0 {
        0
    } else {
        ((count + 1) * 16).div_ceil(13)
    }
}

pub(crate) fn hyperlink_bytes_for_count(count: u64) -> u64 {
    set_capacity_for_count(count) * crate::page_layout::HYPERLINK_ITEM_SIZE as u64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageResource {
    Styles,
    Graphemes,
    Links,
    LinkCells,
    Strings,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ResourceUsage {
    pub used: u64,
    pub capacity: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageUsage {
    pub styles: ResourceUsage,
    pub graphemes: ResourceUsage,
    pub links: ResourceUsage,
    pub link_cells: ResourceUsage,
    pub strings: ResourceUsage,
}

impl PageResource {
    pub const ALL: [Self; 5] = [
        Self::Styles,
        Self::Graphemes,
        Self::Links,
        Self::LinkCells,
        Self::Strings,
    ];

    pub fn get(self, capacity: PageCapacity) -> u64 {
        match self {
            Self::Styles => u64::from(capacity.styles),
            Self::Graphemes => u64::from(capacity.grapheme_bytes),
            Self::Links => u64::from(capacity.hyperlink_bytes),
            Self::LinkCells => u64::from(capacity.hyperlink_cells),
            Self::Strings => u64::from(capacity.string_bytes),
        }
    }

    pub fn set(self, capacity: &mut PageCapacity, value: u64) {
        match self {
            Self::Styles => capacity.styles = value as u16,
            Self::Graphemes => capacity.grapheme_bytes = value as u32,
            Self::Links => capacity.hyperlink_bytes = value as u16,
            Self::LinkCells => capacity.hyperlink_cells = value as u16,
            Self::Strings => capacity.string_bytes = value as u32,
        }
    }

    pub fn maximum(self) -> u64 {
        match self {
            Self::Graphemes | Self::Strings => u64::from(u32::MAX),
            _ => u64::from(u16::MAX),
        }
    }

    pub fn usage(self, usage: PageUsage) -> ResourceUsage {
        match self {
            Self::Styles => usage.styles,
            Self::Graphemes => usage.graphemes,
            Self::Links => usage.links,
            Self::LinkCells => usage.link_cells,
            Self::Strings => usage.strings,
        }
    }
    pub fn for_link(error: HyperlinkFull) -> Option<Self> {
        match error {
            HyperlinkFull::Strings => Some(Self::Strings),
            HyperlinkFull::Set(SetFull::NeedsRehash) => None,
            HyperlinkFull::Set(SetFull::OutOfMemory) => Some(Self::Links),
            HyperlinkFull::Map => Some(Self::LinkCells),
        }
    }
}

/// Temporary ownership when a copy crosses pages or resource admission can relocate them.
#[derive(Clone, Debug)]
pub(crate) struct CellCopy {
    pub cell: Cell,
    pub style: Style,
    pub link: Option<Arc<HyperlinkData>>,
    pub link_id: u16,
    pub text: Option<(Arc<str>, u8)>,
    pub span: Option<SpanPart>,
}

pub(crate) const MAX_SPAN_BYTES: usize = 4096;

pub(crate) fn valid_span_text(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_SPAN_BYTES
        && !text
            .chars()
            .any(|cp| cp <= '\u{1f}' || ('\u{7f}'..='\u{9f}').contains(&cp))
}

/// Each physical part carries its owner so cell moves can repair split spans.
#[derive(Clone, Debug)]
pub(crate) struct SpanPart {
    pub text: Arc<str>,
    pub width: u8,
    pub offset: u8,
}

impl CellCopy {
    pub fn plain(cell: Cell) -> Self {
        Self {
            cell,
            style: Style::default(),
            link: None,
            link_id: 0,
            text: None,
            span: None,
        }
    }
}

// Keys are bounded physical cell slots, never user-provided strings. Mix both
// consecutive and row-strided slots into bucket indices and fingerprints.
#[derive(Default)]
pub(crate) struct SlotHasher(u64);

impl Hasher for SlotHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }

    #[inline]
    fn write_u32(&mut self, slot: u32) {
        let mixed = u64::from(slot).wrapping_mul(0x9e3779b97f4a7c15);
        self.0 = mixed ^ (mixed >> 32);
    }

    fn write(&mut self, _: &[u8]) {
        unreachable!("physical slot maps only hash u32 keys");
    }
}

type SlotMap<T> = HashMap<u32, T, BuildHasherDefault<SlotHasher>>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct Page {
    #[serde(with = "crate::page_capacity_serde")]
    pub capacity: PageCapacity,
    pub columns: u16,
    pub rows: u16,
    pub serial: u64,
    #[serde(skip)]
    pub layout_generation: u64,
    pub styles: StyleAdmission,
    #[serde(skip)]
    pub graphemes: GraphemeAdmission,
    #[serde(skip)]
    pub links: HyperlinkAdmission,
    #[serde(skip)]
    pub cells: crate::compression::CellStorage,
    #[serde(skip)]
    pub headers: Vec<RowHeader>,
    #[serde(skip)]
    pub row_ids: Vec<u64>,
    // Physical row slots, shared by snapshots until their content changes.
    #[serde(skip)]
    pub row_revisions: Vec<u64>,
    #[serde(skip)]
    pub grapheme_map: SlotMap<GraphemeAllocation>,
    #[serde(skip)]
    pub span_map: SlotMap<SpanPart>,
    // Count references within this page, including temporarily split copies.
    #[serde(skip)]
    span_sources: HashMap<usize, (usize, usize)>,
    #[serde(skip)]
    span_bytes: usize,
    #[serde(skip)]
    span_row_counts: Vec<u16>,
    #[serde(skip)]
    pub link_map: SlotMap<u16>,
    // Legacy JSON can give equal native links different display strings or
    // omit their ID. Preserve those uncommon host values outside live words.
    #[serde(skip)]
    link_overrides: SlotMap<Arc<HyperlinkData>>,
    #[serde(skip)]
    override_bytes: usize,
    #[serde(skip)]
    map_bytes: [usize; 5],
    #[serde(skip)]
    owned_bytes: usize,
}

impl Page {
    pub fn new(capacity: PageCapacity, rows: u16, serial: u64) -> Self {
        assert!(rows <= capacity.rows);
        let layout = capacity.layout().expect("validated page capacity");
        let mut page = Self {
            capacity,
            columns: capacity.cols,
            rows,
            serial,
            layout_generation: 0,
            styles: StyleAdmission::new(layout.styles_layout),
            graphemes: GraphemeAdmission::new(
                layout.grapheme_alloc_layout,
                layout.grapheme_map_layout.capacity as usize,
            ),
            links: HyperlinkAdmission::new(
                layout.hyperlink_set_layout,
                layout.string_alloc_layout,
                layout.hyperlink_map_layout.capacity as usize * 80 / 100,
            ),
            cells: {
                #[cfg(feature = "allocation-probe")]
                let _scope = Scope::enter(Kind::PageBuffer);
                vec![Cell::default(); usize::from(capacity.cols) * usize::from(capacity.rows)]
                    .into()
            },
            headers: {
                #[cfg(feature = "allocation-probe")]
                let _scope = Scope::enter(Kind::PageBuffer);
                (0..capacity.rows)
                    .map(|row| RowHeader::new(u32::from(row) * u32::from(capacity.cols)))
                    .collect()
            },
            row_ids: {
                #[cfg(feature = "allocation-probe")]
                let _scope = Scope::enter(Kind::PageBuffer);
                vec![0; usize::from(capacity.rows)]
            },
            row_revisions: {
                #[cfg(feature = "allocation-probe")]
                let _scope = Scope::enter(Kind::PageBuffer);
                vec![0; usize::from(capacity.rows)]
            },
            grapheme_map: SlotMap::default(),
            span_map: SlotMap::default(),
            span_sources: HashMap::new(),
            span_bytes: 0,
            span_row_counts: Vec::new(),
            link_map: SlotMap::default(),
            link_overrides: SlotMap::default(),
            override_bytes: 0,
            map_bytes: [0; 5],
            owned_bytes: 0,
        };
        page.refresh_charge();
        page
    }

    pub fn allocation(&self) -> PageAllocationInfo {
        let layout = self.capacity.layout().expect("validated page capacity");
        PageAllocationInfo {
            columns: self.columns,
            rows: self.rows,
            capacity: self.capacity,
            pooled: layout.pooled(false),
            allocation_bytes: layout.allocation_bytes(false),
        }
    }

    pub fn adjusted_capacity(&self, columns: u16, reflow: bool) -> PageCapacity {
        self.capacity
            .adjust_columns(columns)
            .unwrap_or_else(|_| PageCapacity {
                cols: columns,
                rows: if reflow {
                    self.rows.min(PageCapacity::STANDARD.rows)
                } else {
                    self.rows.min(self.capacity.rows)
                },
                ..self.capacity
            })
    }

    pub fn storage_bytes(&self) -> usize {
        self.owned_bytes + self.cells.storage_bytes()
    }

    pub fn refresh_charge(&mut self) {
        // HashMap::capacity excludes empty buckets; round up to charge the
        // bucket array, control bytes and the sentinel group conservatively.
        fn map_bytes<K, V, S: BuildHasher>(map: &HashMap<K, V, S>) -> usize {
            if map.capacity() == 0 {
                0
            } else {
                map.capacity().next_power_of_two() * (size_of::<(K, V)>() + 1) + 16
            }
        }
        // Deletions can reduce HashMap::capacity without releasing buckets.
        // Keep the largest charge until a rebuild replaces the allocation.
        self.map_bytes[0] = self.map_bytes[0].max(map_bytes(&self.grapheme_map));
        self.map_bytes[1] = self.map_bytes[1].max(map_bytes(&self.link_map));
        self.map_bytes[2] = self.map_bytes[2].max(map_bytes(&self.link_overrides));
        self.map_bytes[3] = self.map_bytes[3].max(map_bytes(&self.span_map));
        self.map_bytes[4] = self.map_bytes[4].max(map_bytes(&self.span_sources));
        self.owned_bytes = size_of::<Self>()
            + self.headers.capacity() * size_of::<RowHeader>()
            + self.row_ids.capacity() * size_of::<u64>()
            + self.row_revisions.capacity() * size_of::<u64>()
            + self.styles.storage_bytes()
            + self.links.storage_bytes()
            + self.graphemes.storage_bytes()
            + self.override_bytes
            + self.span_bytes
            + self.span_row_counts.capacity() * size_of::<u16>()
            + self.map_bytes.iter().sum::<usize>();
    }

    #[inline]
    pub fn slot(&self, row: usize, col: usize) -> usize {
        self.headers[row].offset() + col
    }

    #[inline]
    pub fn row_cells(&self, row: usize) -> &[Cell] {
        let start = self.slot(row, 0);
        &self.cells[start..start + usize::from(self.columns)]
    }

    #[inline]
    pub fn row_cells_mut(&mut self, row: usize) -> &mut [Cell] {
        self.mark_row(row);
        let start = self.slot(row, 0);
        &mut self.cells[start..start + usize::from(self.columns)]
    }

    /// Restored prompt cells also count conservatively, like native snapshots.
    pub(crate) fn has_semantic_prompt(&self) -> bool {
        (0..usize::from(self.rows)).any(|row| {
            let row = self.row(row);
            row.semantic != SemanticContent::Output
                || row
                    .cells
                    .iter()
                    .any(|cell| cell.semantic() == SemanticContent::Prompt)
        })
    }

    /// Decoders establish the hint only after all cells and resources are restored.
    pub(crate) fn restore_blank(&mut self, row: usize) {
        let blank = !self.headers[row].has(RowHeader::MANAGED)
            && self.row_cells(row).iter().all(|cell| cell.bits() == 0);
        self.headers[row].set(RowHeader::BLANK, blank);
    }

    #[inline]
    pub fn row(&self, row: usize) -> RowView<'_> {
        RowView::new(self, row)
    }

    #[inline]
    pub fn style(&self, slot: usize) -> Style {
        let cell = self.cells[slot];
        let mut style = if cell.style_id() == 0 {
            Style::default()
        } else {
            *self.styles.get(cell.style_id())
        };
        if let Some(background) = cell.background() {
            style.background = background;
        }
        style
    }

    #[inline]
    pub fn link_id(&self, slot: usize) -> u16 {
        if self.cells[slot].has_hyperlink() {
            self.link_map[&(slot as u32)]
        } else {
            0
        }
    }

    #[inline]
    pub fn grapheme(&self, slot: usize) -> Option<GraphemeAllocation> {
        self.cells[slot]
            .has_grapheme()
            .then(|| self.grapheme_map[&(slot as u32)])
    }

    pub fn hyperlink(&self, slot: usize) -> Option<&Arc<HyperlinkData>> {
        let id = self.link_id(slot);
        (id != 0).then(|| {
            self.link_overrides
                .get(&(slot as u32))
                .unwrap_or_else(|| self.links.data(id))
        })
    }

    pub fn set_link_data(&mut self, slot: usize, id: u16, data: Arc<HyperlinkData>) {
        if let Some(old) = self.link_overrides.remove(&(slot as u32)) {
            self.override_bytes -= old.storage_bytes();
        }
        if data != *self.links.data(id) {
            self.override_bytes += data.storage_bytes();
            self.link_overrides.insert(slot as u32, data);
        }
    }

    /// Attach already-admitted, previously unlinked cells without growing the page.
    /// The caller marks the completed row once after the cell writes.
    pub fn set_hyperlink_run(
        &mut self,
        row: usize,
        slots: Range<usize>,
        id: u16,
        data: &Arc<HyperlinkData>,
    ) {
        self.links
            .retain_cells(
                id,
                u16::try_from(slots.len()).expect("run fits a physical row"),
            )
            .expect("linked run capacity was checked before writing");
        self.link_map.reserve(slots.len());
        let override_data = data != self.links.data(id);
        for slot in slots {
            debug_assert!(!self.cells[slot].has_hyperlink());
            let old = self.link_map.insert(slot as u32, id);
            debug_assert!(old.is_none());
            if override_data {
                self.set_link_data(slot, id, data.clone());
            }
            self.cells[slot].set_hyperlink(true);
        }
        self.headers[row].set(RowHeader::HYPERLINK, true);
        self.refresh_charge();
    }

    pub fn copy_cell(&self, slot: usize) -> CellCopy {
        let cell = self.cells[slot];
        let link_id = self.link_id(slot);
        CellCopy {
            cell,
            style: if cell.style_id() == 0 {
                Style::default()
            } else {
                *self.styles.get(cell.style_id())
            },
            link: self.hyperlink(slot).cloned(),
            link_id,
            text: self
                .grapheme(slot)
                .map(|allocation| (self.graphemes.text_arc(allocation), allocation.len)),
            span: self.span_map.get(&(slot as u32)).cloned(),
        }
    }

    pub fn set_span_part(&mut self, row: usize, col: usize, part: SpanPart) {
        let slot = self.slot(row, col);
        self.remove_span_part(slot);
        let key = part.text.as_ptr() as usize;
        let entry = self.span_sources.entry(key).or_insert_with(|| {
            let bytes =
                (part.text.len() + 2 * size_of::<usize>()).next_multiple_of(size_of::<usize>());
            self.span_bytes += bytes;
            (0, bytes)
        });
        entry.0 += 1;
        if self.span_row_counts.is_empty() {
            self.span_row_counts
                .resize(usize::from(self.capacity.rows), 0);
        }
        self.span_row_counts[slot / usize::from(self.capacity.cols)] += 1;
        self.span_map.insert(slot as u32, part);
        self.headers[row].set(RowHeader::TEXT_SPANS, true);
        self.mark_row(row);
    }

    pub fn restore_span(
        &mut self,
        row: usize,
        col: usize,
        width: u8,
        text: Arc<str>,
    ) -> Result<(), &'static str> {
        if row >= usize::from(self.rows)
            || !(1..=7).contains(&width)
            || col
                .checked_add(usize::from(width))
                .is_none_or(|end| end > usize::from(self.columns))
            || !valid_span_text(&text)
        {
            return Err("invalid text span");
        }
        let start = self.slot(row, col);
        if (start..start + usize::from(width)).any(|slot| {
            self.span_map.contains_key(&(slot as u32))
                || self.cells[slot].width() != 1
                || self.cells[slot].spacer_head()
        }) {
            return Err("overlapping text span");
        }
        for offset in 0..width {
            self.set_span_part(
                row,
                col + usize::from(offset),
                SpanPart {
                    text: text.clone(),
                    width,
                    offset,
                },
            );
        }
        self.refresh_charge();
        Ok(())
    }

    fn remove_span_part(&mut self, slot: usize) {
        if let Some(part) = self.span_map.remove(&(slot as u32)) {
            self.span_row_counts[slot / usize::from(self.capacity.cols)] -= 1;
            let key = part.text.as_ptr() as usize;
            let entry = self
                .span_sources
                .get_mut(&key)
                .expect("span source is retained");
            entry.0 -= 1;
            if entry.0 == 0 {
                self.span_bytes -= entry.1;
                self.span_sources.remove(&key);
            }
        }
    }

    /// Erase spans intersected by a write, including parts outside its bounds.
    pub fn erase_spans_for_write(
        &mut self,
        row: usize,
        start: usize,
        end: usize,
        background: Color,
    ) {
        if !self.headers[row].has(RowHeader::TEXT_SPANS) {
            return;
        }
        let offset = self.slot(row, 0);
        let mut changed = false;
        for col in start..end.min(usize::from(self.columns)) {
            if let Some(part) = self.span_map.get(&((offset + col) as u32)) {
                changed = true;
                let first = col.saturating_sub(usize::from(part.offset));
                let last = (first + usize::from(part.width)).min(usize::from(self.columns));
                for x in first..last {
                    self.clear_cell(offset + x, background);
                    // A colored blank stores its background in the codepoint union.
                    if first < start && background == Color::Default {
                        self.cells[offset + x].set_codepoint(Some(' '));
                    }
                }
                self.mark_row(row);
            }
        }
        if changed {
            let count = self.span_row_counts[offset / usize::from(self.capacity.cols)];
            self.headers[row].set(RowHeader::TEXT_SPANS, count != 0);
            self.refresh_charge();
        }
    }

    #[inline]
    pub fn mark_cell(&mut self, row: usize, cell: Cell) {
        let header = &mut self.headers[row];
        if cell.style_id() != 0 {
            header.set(RowHeader::STYLED, true);
        }
        if cell.has_hyperlink() {
            header.set(RowHeader::HYPERLINK, true);
        }
        if cell.has_grapheme() {
            header.set(RowHeader::GRAPHEME, true);
        }
        if cell.codepoint() == Some(crate::graphics::unicode::PLACEHOLDER) {
            header.set(RowHeader::PLACEHOLDER, true);
        }
        self.mark_row(row);
    }

    #[inline]
    pub fn mark_row(&mut self, row: usize) {
        self.headers[row].mark_written();
        self.refresh_row_revision(row);
    }

    #[inline]
    pub fn mark_dirty(&mut self, row: usize) {
        self.headers[row].set(RowHeader::DIRTY, true);
        self.refresh_row_revision(row);
    }

    #[inline]
    fn refresh_row_revision(&mut self, row: usize) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let slot = self.headers[row].offset() / usize::from(self.capacity.cols);
        self.row_revisions[slot] = NEXT
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .expect("row revisions exhausted");
    }

    #[inline]
    pub fn replace_simple_styles(&mut self, old: u16, new: u16, count: usize) {
        if old != new && count != 0 {
            let count = u16::try_from(count).expect("run fits a physical row");
            self.styles.release_many(old, count);
            self.styles.retain_many(new, count);
        }
    }

    pub fn clear_cell(&mut self, slot: usize, background: Color) {
        self.remove_span_part(slot);
        let cell = self.cells[slot];
        self.styles.release(cell.style_id());
        if cell.has_hyperlink() {
            let id = self
                .link_map
                .remove(&(slot as u32))
                .expect("linked cell has a map entry");
            self.links.release_cell(id);
            if let Some(data) = self.link_overrides.remove(&(slot as u32)) {
                self.override_bytes -= data.storage_bytes();
            }
        }
        if cell.has_grapheme() {
            let allocation = self
                .grapheme_map
                .remove(&(slot as u32))
                .expect("grapheme cell has a map entry");
            self.graphemes.release(allocation);
        }
        self.cells[slot] = Cell::blank(background);
    }

    pub fn clear_links(&mut self) {
        for (slot, id) in self.link_map.drain() {
            self.cells[slot as usize].set_hyperlink(false);
            self.links.release_cell(id);
        }
        self.link_overrides.clear();
        self.override_bytes = 0;
        for row in 0..usize::from(self.rows) {
            if self.headers[row].has(RowHeader::HYPERLINK) {
                self.mark_row(row);
            }
        }
        self.refresh_charge();
    }

    pub fn reset_row(&mut self, row: usize, id: u64, background: Color) {
        let start = self.slot(row, 0);
        let released_payload = self.headers[row]
            .has(RowHeader::GRAPHEME | RowHeader::HYPERLINK | RowHeader::TEXT_SPANS);
        if background == Color::Default && self.headers[row].has(RowHeader::BLANK) {
            // Fresh and already cleared rows need only their metadata reset.
        } else if self.headers[row].has(RowHeader::MANAGED) {
            for slot in start..start + usize::from(self.columns) {
                self.clear_cell(slot, background);
            }
        } else {
            self.row_cells_mut(row).fill(Cell::blank(background));
        }
        self.headers[row].reset();
        self.headers[row].set(RowHeader::BLANK, background == Color::Default);
        self.row_ids[row] = id;
        self.mark_dirty(row);
        if released_payload {
            self.refresh_charge();
        }
    }

    pub fn expose(&mut self, id: u64, background: Color) {
        assert!(self.rows < self.capacity.rows);
        let row = usize::from(self.rows);
        // New, truncated, and recycled rows already have default cells and
        // reset, dirty headers. Exposing them only assigns their identity.
        debug_assert!(self.row_cells(row).iter().all(|cell| cell.bits() == 0));
        debug_assert!(self.headers[row].has(RowHeader::DIRTY));
        if background == Color::Default {
            self.row_ids[row] = id;
        } else {
            self.reset_row(row, id, background);
        }
        self.rows += 1;
    }

    pub fn rotate_rows(&mut self, range: Range<usize>, up: bool) {
        for header in &mut self.headers[range.clone()] {
            header.set(RowHeader::DIRTY, true);
        }
        if up {
            self.headers[range.clone()].rotate_left(1);
            self.row_ids[range].rotate_left(1);
        } else {
            self.headers[range.clone()].rotate_right(1);
            self.row_ids[range].rotate_right(1);
        }
        self.layout_generation = self.layout_generation.wrapping_add(1);
    }

    pub fn remove_prefix(&mut self, count: usize) {
        for row in 0..count {
            self.reset_row(row, 0, Color::Default);
        }
        self.headers[..usize::from(self.rows)].rotate_left(count);
        self.row_ids[..usize::from(self.rows)].rotate_left(count);
        self.rows -= count as u16;
        self.layout_generation = self.layout_generation.wrapping_add(1);
    }

    pub fn truncate(&mut self, rows: usize) {
        for row in rows..usize::from(self.rows) {
            self.reset_row(row, 0, Color::Default);
        }
        self.rows = rows as u16;
        self.layout_generation = self.layout_generation.wrapping_add(1);
    }

    pub fn recyclable(&self, capacity: PageCapacity) -> bool {
        self.capacity == capacity
    }

    pub fn recycle(&mut self, capacity: PageCapacity, serial: u64) {
        // An exhausted reflow page can change width within the same allocation.
        // Vec retains its cell allocation whenever the new capacity fits.
        #[cfg(feature = "allocation-probe")]
        let _scope = Scope::enter(Kind::PageBuffer);
        self.cells.fill(Cell::default());
        self.cells.resize(
            usize::from(capacity.cols) * usize::from(capacity.rows),
            Cell::default(),
        );
        self.headers
            .resize(usize::from(capacity.rows), RowHeader::default());
        self.row_ids.resize(usize::from(capacity.rows), 0);
        self.row_ids.fill(0);
        self.row_revisions.resize(usize::from(capacity.rows), 0);
        self.row_revisions.fill(0);
        for (row, header) in self.headers.iter_mut().enumerate() {
            *header = RowHeader::new((row * usize::from(capacity.cols)) as u32);
        }
        #[cfg(feature = "allocation-probe")]
        drop(_scope);
        self.styles.reset();
        self.graphemes.reset();
        self.links.reset();
        self.link_map.clear();
        self.link_overrides.clear();
        self.override_bytes = 0;
        self.grapheme_map.clear();
        self.span_map.clear();
        self.span_sources.clear();
        self.span_bytes = 0;
        self.span_row_counts.clear();
        self.capacity = capacity;
        self.columns = capacity.cols;
        self.rows = 0;
        self.serial = serial;
        self.layout_generation = self.layout_generation.wrapping_add(1);
        self.refresh_charge();
    }

    pub fn erase(
        &mut self,
        row: usize,
        mut start: usize,
        mut end: usize,
        background: Color,
        protected: bool,
    ) {
        if background == Color::Default && self.headers[row].has(RowHeader::BLANK) {
            return;
        }
        let view = self.row(row);
        if start >= view.cells.len() || start >= end {
            return;
        }
        end = end.min(view.cells.len());
        start = view.cell_span(start).start;
        let last = view.cell_span(end - 1);
        end = (last.start + usize::from(last.width)).min(view.cells.len());
        let offset = self.slot(row, 0);
        let mut released_payload = false;
        let mut repair = self.headers[row].has(RowHeader::TEXT_SPANS);
        for slot in offset + start..offset + end {
            if !protected || !self.cells[slot].protected() {
                repair |= self.cells[slot].spacer_head();
                released_payload |= self.cells[slot].has_grapheme()
                    || self.cells[slot].has_hyperlink()
                    || self.span_map.contains_key(&(slot as u32));
                self.clear_cell(slot, background);
            }
        }
        self.mark_row(row);
        if repair {
            self.repair_wide(row, background);
        }
        if !protected && start == 0 && end == usize::from(self.columns) {
            self.headers[row].set(RowHeader::MANAGED | RowHeader::PLACEHOLDER, false);
            self.headers[row].set(RowHeader::BLANK, background == Color::Default);
        }
        if released_payload {
            self.refresh_charge();
        }
    }

    fn swap_cells(&mut self, a: usize, b: usize) {
        let left = self.span_map.remove(&(a as u32));
        let right = self.span_map.remove(&(b as u32));
        if left.is_some() != right.is_some() {
            let a_row = a / usize::from(self.capacity.cols);
            let b_row = b / usize::from(self.capacity.cols);
            if left.is_some() {
                self.span_row_counts[a_row] -= 1;
                self.span_row_counts[b_row] += 1;
            } else {
                self.span_row_counts[b_row] -= 1;
                self.span_row_counts[a_row] += 1;
            }
        }
        if let Some(value) = left {
            self.span_map.insert(b as u32, value);
        }
        if let Some(value) = right {
            self.span_map.insert(a as u32, value);
        }
        let swap = |map: &mut SlotMap<_>| {
            let left = map.remove(&(a as u32));
            let right = map.remove(&(b as u32));
            if let Some(value) = left {
                map.insert(b as u32, value);
            }
            if let Some(value) = right {
                map.insert(a as u32, value);
            }
        };
        if self.cells[a].has_hyperlink() || self.cells[b].has_hyperlink() {
            swap(&mut self.link_map);
            let left = self.link_overrides.remove(&(a as u32));
            let right = self.link_overrides.remove(&(b as u32));
            if let Some(value) = left {
                self.link_overrides.insert(b as u32, value);
            }
            if let Some(value) = right {
                self.link_overrides.insert(a as u32, value);
            }
        }
        // Separate closure because the maps have different value types.
        if self.cells[a].has_grapheme() || self.cells[b].has_grapheme() {
            let left = self.grapheme_map.remove(&(a as u32));
            let right = self.grapheme_map.remove(&(b as u32));
            if let Some(value) = left {
                self.grapheme_map.insert(b as u32, value);
            }
            if let Some(value) = right {
                self.grapheme_map.insert(a as u32, value);
            }
        }
        self.cells.swap(a, b);
    }

    pub fn move_cells(
        &mut self,
        source_row: usize,
        destination_row: usize,
        columns: Range<usize>,
        background: Color,
    ) {
        debug_assert_ne!(source_row, destination_row);
        let source = self.slot(source_row, columns.start);
        let destination = self.slot(destination_row, columns.start);
        let len = columns.len();
        let offset_resources = RowHeader::GRAPHEME | RowHeader::HYPERLINK | RowHeader::TEXT_SPANS;
        let source_header = self.headers[source_row];
        let destination_header = self.headers[destination_row];
        if !source_header.has(offset_resources | RowHeader::PLACEHOLDER)
            && !destination_header.has(offset_resources)
        {
            // Style IDs move with the cells. Only the overwritten references are lost.
            if destination_header.has(RowHeader::STYLED) {
                for cell in &self.cells[destination..destination + len] {
                    self.styles.release(cell.style_id());
                }
            }
            self.cells.copy_within(source..source + len, destination);
            self.cells[source..source + len].fill(Cell::blank(background));
            self.headers[destination_row].set(
                RowHeader::STYLED,
                source_header.has(RowHeader::STYLED) || destination_header.has(RowHeader::STYLED),
            );
            self.mark_row(destination_row);
        } else {
            for i in 0..len {
                self.clear_cell(destination + i, background);
                self.swap_cells(source + i, destination + i);
                self.mark_cell(destination_row, self.cells[destination + i]);
            }
        }
    }

    pub fn shift_cells(
        &mut self,
        row: usize,
        range: Range<usize>,
        count: usize,
        right: bool,
        background: Color,
    ) {
        let offset = self.slot(row, 0);
        if right {
            for i in (range.start + count..range.end).rev() {
                self.clear_cell(offset + i, background);
                self.swap_cells(offset + i - count, offset + i);
            }
            for i in range.start..range.start + count {
                self.clear_cell(offset + i, background);
            }
        } else {
            for i in range.start..range.end - count {
                self.clear_cell(offset + i, background);
                self.swap_cells(offset + i + count, offset + i);
            }
            for i in range.end - count..range.end {
                self.clear_cell(offset + i, background);
            }
        }
        self.repair_wide(row, background);
        self.refresh_charge();
    }

    pub fn repair_wide(&mut self, row: usize, background: Color) {
        let start = self.slot(row, 0);
        let len = usize::from(self.columns);
        let gap_start = if self.headers[row].has(RowHeader::WRAPPED) {
            self.row_cells(row)
                .iter()
                .rposition(|c| !c.spacer_head())
                .map_or(0, |x| x + 1)
        } else {
            len
        };
        let mut has_spans = false;
        for col in 0..len {
            let cell = self.cells[start + col];
            if cell.spacer_head() && col < gap_start {
                self.cells[start + col].set_spacer_head(false);
            }
            if let Some(part) = self.span_map.get(&((start + col) as u32)) {
                let offset = usize::from(part.offset);
                let width = usize::from(part.width);
                let valid = (1..=7).contains(&width)
                    && offset < width
                    && col >= offset
                    && col - offset + width <= len
                    && (0..width).all(|i| {
                        self.span_map
                            .get(&((start + col - offset + i) as u32))
                            .is_some_and(|p| {
                                usize::from(p.offset) == i
                                    && p.width == part.width
                                    && Arc::ptr_eq(&p.text, &part.text)
                            })
                    });
                if !valid {
                    self.clear_cell(start + col, background);
                } else {
                    has_spans = true;
                }
            }
            if cell.width() == 0 && (col == 0 || self.cells[start + col - 1].width() != 2)
                || cell.width() == 2 && (col + 1 == len || self.cells[start + col + 1].width() != 0)
            {
                self.clear_cell(start + col, background);
            }
        }
        self.headers[row].set(RowHeader::TEXT_SPANS, has_spans);
        self.mark_row(row);
    }

    /// Read live resource counts and arena bitmaps without touching cell storage.
    pub fn usage(&self) -> PageUsage {
        let layout = self.capacity.metadata().expect("validated page capacity");
        PageUsage {
            styles: ResourceUsage {
                used: self.styles.count() as u64,
                capacity: layout.styles_layout.cap as u64,
            },
            graphemes: ResourceUsage {
                used: self.graphemes.used_bytes() as u64,
                capacity: (layout.grapheme_alloc_layout.bitmap_count * 64 * 16) as u64,
            },
            links: ResourceUsage {
                used: self.links.count() as u64,
                capacity: layout.hyperlink_set_layout.cap as u64,
            },
            link_cells: ResourceUsage {
                used: self.link_map.len() as u64,
                capacity: u64::from(layout.hyperlink_map_layout.capacity) * 80 / 100,
            },
            strings: ResourceUsage {
                used: self.links.used_string_bytes() as u64,
                capacity: (layout.string_alloc_layout.bitmap_count * 64 * 32) as u64,
            },
        }
    }

    /// Rebuild admission transactionally: failures leave live words and maps intact.
    pub fn rebuild(&mut self, grow: Option<PageResource>) -> Result<(), SetFull> {
        #[cfg(feature = "allocation-probe")]
        let _scope = Scope::rebuild(grow.is_some());
        let mut capacity = self.capacity;
        if let Some(resource) = grow {
            let old = resource.get(capacity);
            let default = resource.get(PageCapacity::default());
            let maximum = resource.maximum();
            if old == maximum {
                return Err(SetFull::OutOfMemory);
            }
            let usage = resource.usage(self.usage()).used;
            let used = if resource == PageResource::Links {
                hyperlink_bytes_for_count(usage)
            } else {
                usage
            };
            let increased = if old == 0 {
                default
            } else {
                (old * 2).min(maximum)
            };
            resource.set(&mut capacity, increased);
            capacity.layout().map_err(|_| SetFull::OutOfMemory)?;
            if used != 0 && self.rows != 0 {
                let density = used * u64::from(capacity.rows) / u64::from(self.rows);
                let floor = match resource {
                    PageResource::Styles | PageResource::Graphemes => {
                        resource.get(PageCapacity::STANDARD)
                    }
                    PageResource::Links => hyperlink_bytes_for_count(u64::from(capacity.rows)),
                    PageResource::LinkCells => u64::from(capacity.rows),
                    PageResource::Strings => u64::from(capacity.rows) * 64,
                };
                let base = old.max(floor);
                let projected = (density + density / 4).min(base * 32).min(maximum);
                if projected > increased {
                    let mut projected_capacity = capacity;
                    resource.set(&mut projected_capacity, projected);
                    if projected_capacity.layout().is_ok() {
                        capacity = projected_capacity;
                    }
                }
            }
        }
        let layout = capacity.metadata().unwrap();
        let mut styles = StyleAdmission::new(layout.styles_layout);
        let mut graphemes = GraphemeAdmission::new(
            layout.grapheme_alloc_layout,
            layout.grapheme_map_layout.capacity as usize,
        );
        let mut links = HyperlinkAdmission::new(
            layout.hyperlink_set_layout,
            layout.string_alloc_layout,
            layout.hyperlink_map_layout.capacity as usize * 80 / 100,
        );
        styles.reserve_entries(self.styles.count());
        links.reserve_entries(&self.links);
        let mut grapheme_map =
            SlotMap::with_capacity_and_hasher(self.grapheme_map.len(), Default::default());
        let mut link_map =
            SlotMap::with_capacity_and_hasher(self.link_map.len(), Default::default());
        let mut pending = Vec::new();
        for row in 0..usize::from(self.rows) {
            if !self.headers[row].has(RowHeader::MANAGED) {
                continue;
            }
            let start = self.slot(row, 0);
            for slot in start..start + usize::from(self.columns) {
                let cell = self.cells[slot];
                if let Some(allocation) = self.grapheme(slot) {
                    let next = graphemes.acquire(allocation.len)?;
                    graphemes.set_text(next, self.graphemes.text_arc(allocation));
                    grapheme_map.insert(slot as u32, next);
                }
                if cell.has_hyperlink() {
                    let id = self.link_id(slot);
                    let next = links
                        .copy_from(&self.links, id)
                        .map_err(|_| SetFull::OutOfMemory)?;
                    link_map.insert(slot as u32, next);
                }
                if cell.style_id() != 0 {
                    let id = styles
                        .acquire_with_id(*self.styles.get(cell.style_id()), cell.style_id())?;
                    pending.push((slot, id));
                }
            }
        }
        for (slot, id) in pending {
            self.cells[slot].set_style_id(id);
        }
        self.capacity = capacity;
        self.styles = styles;
        self.graphemes = graphemes;
        self.links = links;
        self.grapheme_map = grapheme_map;
        self.link_map = link_map;
        self.map_bytes = [
            0,
            0,
            self.map_bytes[2],
            self.map_bytes[3],
            self.map_bytes[4],
        ];
        self.layout_generation = self.layout_generation.wrapping_add(1);
        self.refresh_charge();
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn moving_styled_cells_transfers_only_the_source_references() {
    let mut page = Page::new(
        PageCapacity {
            cols: 8,
            rows: 2,
            ..PageCapacity::STANDARD
        },
        2,
        0,
    );
    let bold = page
        .styles
        .acquire(Style {
            bold: true,
            ..Style::default()
        })
        .unwrap();
    let italic = page
        .styles
        .acquire(Style {
            italic: true,
            ..Style::default()
        })
        .unwrap();
    for (row, style, text) in [(0, bold, 'A'), (1, italic, 'B')] {
        page.styles.retain_many(style, 3);
        for col in 2..6 {
            let slot = page.slot(row, col);
            page.cells[slot].set_style_id(style);
            page.cells[slot].set_codepoint(Some(text));
            page.mark_cell(row, page.cells[slot]);
        }
    }
    page.move_cells(0, 1, 3..6, Color::Indexed(4));
    assert_eq!(page.styles.reference_count(bold), 4);
    assert_eq!(page.styles.reference_count(italic), 1);
    assert!(page.row(1).style(2).italic);
    for col in 3..6 {
        assert_eq!(page.row(0).style(col).background, Color::Indexed(4));
        assert_eq!(page.row(1).cells[col].codepoint(), Some('A'));
        assert!(page.row(1).style(col).bold);
    }
}

#[cfg(test)]
mod text_span_tests {
    use super::*;

    #[test]
    fn text_span_sources_are_charged_once_and_released_with_their_last_part() {
        let mut page = Page::new(
            PageCapacity {
                cols: 10,
                rows: 2,
                ..PageCapacity::STANDARD
            },
            2,
            0,
        );
        let source: Arc<str> = Arc::from("x".repeat(MAX_SPAN_BYTES));
        let initial = page.storage_bytes();
        page.restore_span(0, 1, 7, source.clone()).unwrap();
        page.restore_span(1, 1, 7, source.clone()).unwrap();
        assert_eq!(page.span_bytes, MAX_SPAN_BYTES + 2 * size_of::<usize>());
        assert_eq!(page.span_sources.len(), 1);
        assert_eq!(page.span_map.len(), 14);
        assert!(page.storage_bytes() > initial + MAX_SPAN_BYTES);
        let clone = page.clone();
        page.erase(0, 3, 4, Color::Default, false);
        assert_eq!(page.span_sources.len(), 1);
        assert_eq!(page.span_map.len(), 7);
        assert!(!page.headers[0].has(RowHeader::TEXT_SPANS));
        page.reset_row(1, 5, Color::Default);
        assert_eq!(page.span_bytes, 0);
        assert!(page.span_sources.is_empty());
        assert!(page.span_map.is_empty());
        assert_eq!(clone.row(0).text(1).as_str(), &*source);
        assert!(clone.headers[0].has(RowHeader::TEXT_SPANS));
        page.restore_span(0, 0, 1, Arc::from("a")).unwrap();
        assert_eq!(page.span_bytes, 3 * size_of::<usize>());
    }

    #[test]
    fn text_span_metadata_survives_row_rotation_moves_and_resource_rebuilds() {
        let mut page = Page::new(
            PageCapacity {
                cols: 10,
                rows: 3,
                ..PageCapacity::STANDARD
            },
            3,
            0,
        );
        page.restore_span(0, 2, 3, Arc::from("content")).unwrap();
        let revision = page.row(0).revision();
        page.rotate_rows(0..3, true);
        assert_eq!(page.row(2).text(2).as_str(), "content");
        page.move_cells(2, 1, 2..5, Color::Default);
        page.repair_wide(2, Color::Default);
        page.repair_wide(1, Color::Default);
        page.rebuild(Some(PageResource::Graphemes)).unwrap();
        assert_eq!(page.row(1).text(2).as_str(), "content");
        assert!(page.headers[1].has(RowHeader::TEXT_SPANS));
        assert!(!page.headers[2].has(RowHeader::TEXT_SPANS));
        assert_ne!(page.row(1).revision(), revision);
        assert_eq!(
            page.span_row_counts
                .iter()
                .map(|&n| usize::from(n))
                .sum::<usize>(),
            3
        );
        page.erase_spans_for_write(1, 3, 4, Color::Default);
        assert_eq!(page.span_bytes, 0);
        assert!(!page.headers[1].has(RowHeader::TEXT_SPANS));
    }
}
