use super::*;
use std::ops::Range;

#[derive(Clone, Copy)]
struct ReflowRow {
    id: u64,
    wrapped: bool,
    continuation: bool,
    semantic: SemanticContent,
}

#[derive(Clone, Copy)]
struct ReflowStyle {
    page: (u64, u64),
    source: u16,
    destination: u16,
}

impl Screen {
    // Keep the destination row in hand across style changes, like Ghostty's
    // ReflowCursor. Resource growth and linked cells use the scalar fallback.
    fn copy_reflow_runs(
        &mut self,
        source: &Page,
        range: Range<usize>,
        col: usize,
        style_cache: &mut Option<ReflowStyle>,
    ) -> usize {
        let page = self.pages.pages.back_mut().unwrap();
        let row = usize::from(page.rows) - 1;
        let start = page.slot(row, col);
        let mut cells = &source.cells[range.start..range.end];
        let mut copied = 0;
        while let Some(cell) = cells.first() {
            if cell.width() == 0
                || cell.spacer_head()
                || cell.has_hyperlink()
                || (cell.background().is_some() && cell.style_id() != 0)
            {
                break;
            }
            let pattern = cell.bits() & crate::printing::DEST_MASK;
            let count = if cell.has_grapheme() {
                let width = usize::from(cell.width());
                if width > cells.len() || width == 2 && cells[1].width() != 0 {
                    break;
                }
                width
            } else if cell.width() == 2 {
                let mut tail = *cell;
                tail.set_width(0);
                crate::printing::destination_wide(
                    cells,
                    [pattern, tail.bits() & crate::printing::DEST_MASK],
                )
            } else {
                crate::printing::destination_narrow(cells, pattern)
            };
            if count == 0 {
                break;
            }
            let allocation = if cell.has_grapheme() {
                let from = source.grapheme(range.start + copied).unwrap();
                let Ok(to) = page.graphemes.acquire(from.len) else {
                    break;
                };
                Some((from, to))
            } else {
                None
            };
            let source_id = cell.style_id();
            let id = if source_id == 0 {
                0
            } else if let Some(cached) = style_cache.filter(|cached| {
                cached.page == (page.serial, page.layout_generation) && cached.source == source_id
            }) {
                page.styles.retain_many(cached.destination, count as u16);
                cached.destination
            } else {
                let bytes = page.styles.storage_bytes();
                let Ok(id) = page
                    .styles
                    .acquire_with_id(*source.styles.get(source_id), source_id)
                else {
                    if let Some((_, allocation)) = allocation {
                        page.graphemes.release(allocation);
                    }
                    break;
                };
                page.styles.retain_many(id, (count - 1) as u16);
                if page.styles.storage_bytes() != bytes {
                    page.refresh_charge();
                }
                *style_cache = Some(ReflowStyle {
                    page: (page.serial, page.layout_generation),
                    source: source_id,
                    destination: id,
                });
                id
            };
            let slot = start + copied;
            if let Some((from, to)) = allocation {
                page.graphemes.set_text(to, source.graphemes.text_arc(from));
                page.grapheme_map.insert(slot as u32, to);
            }
            let destination = &mut page.cells[slot..slot + count];
            destination.copy_from_slice(&cells[..count]);
            if cell.width() == 2 {
                // Reflow normalizes tails even for independently edited snapshots.
                for pair in destination.as_chunks_mut::<2>().0 {
                    pair[0].set_style_id(id);
                    pair[1] = pair[0];
                    pair[1].set_codepoint(None);
                    pair[1].set_width(0);
                }
            } else if id != source_id {
                for cell in destination {
                    cell.set_style_id(id);
                }
            }
            page.mark_cell(row, page.cells[slot]);
            copied += count;
            cells = &cells[count..];
        }
        copied
    }

    fn reflow_row_state(&mut self) -> ReflowRow {
        ReflowRow {
            id: self.next_row_id(),
            wrapped: false,
            continuation: false,
            semantic: SemanticContent::Output,
        }
    }

    fn apply_reflow_row(&mut self, state: ReflowRow) {
        let page = self.pages.pages.back_mut().unwrap();
        let row = usize::from(page.rows) - 1;
        page.row_ids[row] = state.id;
        let header = &mut page.headers[row];
        header.set(RowHeader::WRAPPED, state.wrapped);
        header.set(RowHeader::CONTINUATION, state.continuation);
        header.set_semantic(state.semantic);
        header.set(RowHeader::DIRTY, true);
    }

    fn reflow_expose(&mut self, capacity: crate::PageCapacity, id: u64, spare: &mut Option<Page>) {
        if self
            .pages
            .pages
            .back()
            .is_none_or(|page| page.rows == page.capacity.rows)
        {
            let serial = self.pages.fresh_serial();
            let reusable = spare.as_ref().is_some_and(|page| {
                page.capacity.styles == capacity.styles
                    && page.capacity.grapheme_bytes == capacity.grapheme_bytes
                    && page.capacity.hyperlink_bytes == capacity.hyperlink_bytes
                    && page.capacity.hyperlink_cells == capacity.hyperlink_cells
                    && page.capacity.string_bytes == capacity.string_bytes
            });
            let page = if reusable {
                let mut page = spare.take().unwrap();
                page.recycle(capacity, serial);
                page
            } else {
                Page::new(capacity, 0, serial)
            };
            self.pages.pages.push_back(page);
        }
        self.pages
            .pages
            .back_mut()
            .unwrap()
            .expose(id, Color::Default);
    }

    fn ensure_reflow_row(
        &mut self,
        output: &[ReflowRow],
        line: ReflowRow,
        capacity: crate::PageCapacity,
        spare: &mut Option<Page>,
        exposed_rows: &mut usize,
    ) {
        if *exposed_rows > output.len() {
            self.apply_reflow_row(line);
        }
        while *exposed_rows <= output.len() {
            let index = *exposed_rows;
            let state = output.get(index).copied().unwrap_or(line);
            self.reflow_expose(capacity, state.id, spare);
            self.apply_reflow_row(state);
            *exposed_rows += 1;
        }
    }

    pub(crate) fn resize(
        &mut self,
        cols: usize,
        rows: usize,
        reflow: bool,
        tmux: bool,
        prompt_redraw: PromptRedraw,
    ) {
        let prompt_start = self.prompt_redraw_start(prompt_redraw);
        self.extra_cursors.resize(cols, rows);
        if cols != self.columns {
            if reflow && let Some(history) = &mut self.tmux_history {
                history.generation = history.generation.wrapping_add(1);
            }
            if !tmux {
                self.tmux_capture_known = false;
                self.tmux_capture_rows.clear();
            }
        }
        self.tracked.prune();
        let viewport_top = (self.viewport_offset > 0).then(|| self.viewport_top());
        if self.viewport_offset > 0 && self.viewport_offset < self.history_len() {
            self.viewport_pin = viewport_top;
        }
        if self.viewport_pin.is_none() {
            self.viewport_pin = self.all_rows().next().map(|row| GridPoint {
                row: row.id,
                col: 0,
            });
        }
        let viewport_pinned = viewport_top.is_some() && viewport_top == self.viewport_pin;
        let viewport_at_top = self.viewport_offset > 0 && !viewport_pinned;
        if viewport_top.is_none() {
            self.viewport_pin_column = 0;
        }
        self.release_cursor_style();
        self.release_cursor_link();
        let old_cols = self.columns;
        let old_rows = self.height;
        let cursor_y = self.cursor.row;
        let old_cursor = GridPoint {
            row: self.row(cursor_y).id,
            col: self.cursor.col,
        };
        let cursor_index = self.history_len() + cursor_y;
        let mut saved_point = self.saved_cursor.as_ref().and_then(|saved| {
            (saved.cursor.row < self.height).then(|| GridPoint {
                row: self.row(saved.cursor.row).id,
                col: saved.cursor.col,
            })
        });
        let height_first = reflow && (tmux || cols <= old_cols);
        if height_first {
            self.resize_height(old_cols, old_rows, rows, old_cursor, saved_point, tmux);
        }
        self.columns = cols;
        let mut mapped_cursor = old_cursor;
        if cols != old_cols && reflow {
            if tmux {
                self.expand_unreflowable_tabs(cols);
            }
            let capture =
                (tmux && self.tmux_capture_known).then(|| self.reflow_capture_metadata(cols));
            if capture.is_none() {
                self.tmux_capture_rows.clear();
            }
            let height = if height_first { rows } else { old_rows };
            let active_start = self.pages.total_rows().saturating_sub(height);
            let cursor_index = if height_first && !tmux && rows != old_rows {
                self.row_index_by_id(old_cursor.row).unwrap_or(cursor_index)
            } else {
                cursor_index
            };
            let through_cursor = (cursor_index + 1).saturating_sub(active_start);
            let old_wrapped = self
                .rows()
                .take(through_cursor)
                .filter(|row| row.wrap_continuation)
                .count();
            let shell_rows = self.all_rows().map(|r| r.id).collect::<Vec<_>>();
            let row_times = std::mem::take(&mut self.tmux_row_times);
            let row_flags = std::mem::take(&mut self.tmux_row_flags);
            let mut shell_points = self.tmux_shell_points();
            shell_points.sort_unstable();
            let mut source_pages = std::mem::take(&mut self.pages);
            let first_capacity = source_pages
                .pages
                .front()
                .unwrap()
                .adjusted_capacity(cols as u16, false);
            self.pages.append(first_capacity, 1);
            let mut graphics_points: Vec<_> = self
                .graphics
                .placements
                .iter()
                .filter(|p| !p.virtual_placement && p.parent.is_none())
                .map(|p| (p.row, p.col))
                .collect();
            graphics_points.sort_unstable();
            graphics_points.dedup();
            let mut map = HashMap::<GridPointKey, GridPoint>::new();
            let mut wanted = Vec::new();
            let mut output = Vec::new();
            let mut line = self.reflow_row_state();
            self.apply_reflow_row(line);
            let mut exposed_rows = 1;
            let (mut x, mut written_rows) = (0usize, 0usize);
            let mut blanking = false;
            let mut spare = None;
            while let Some(source_page) = source_pages.pages.pop_front() {
                let capacity = source_page.adjusted_capacity(cols as u16, true);
                // Source IDs are page-local; destination rebuilds can remap IDs.
                let mut style_cache = None;
                for source_row in 0..usize::from(source_page.rows) {
                    let old = source_page.row(source_row);
                    let blank_row = blanking || prompt_start == Some(old.id);
                    if blank_row && x > 0 {
                        self.apply_reflow_row(line);
                        output.push(line);
                        line = self.reflow_row_state();
                        x = 0;
                    }
                    blanking = blank_row && prompt_redraw == PromptRedraw::All;
                    let unmanaged = !source_page.headers[source_row].has(RowHeader::MANAGED);
                    wanted.clear();
                    let mut used = if blank_row {
                        0
                    } else if tmux && self.tmux_capture_known {
                        self.tmux_capture_rows
                            .get(&old.id)
                            .map_or(0, |bounds| bounds.0)
                    } else if old.wrapped {
                        old.cells.len()
                    } else {
                        old.used()
                    };
                    // C retains blank tail rows, so new wraps push old rows into history.
                    if tmux {
                        used = used.max(1);
                    }
                    // Hard breaks already reset x; pending wrap also starts
                    // the next source row at destination column zero.
                    let pin_x = if x == cols { 0 } else { x };
                    let mut keep_pin = |point: &mut GridPoint| {
                        if point.row == old.id {
                            if point.col >= used {
                                point.col = point.col.min(cols - 1 - pin_x);
                            }
                            used = used.max(point.col + 1);
                            wanted.push(point.col);
                        }
                    };
                    if let Some(point) = &mut self.viewport_pin {
                        keep_pin(point);
                    }
                    for point in self.tracked.0.values_mut().flatten() {
                        keep_pin(point);
                    }
                    if let Some(selection) = &mut self.selection {
                        keep_pin(&mut selection.start);
                        keep_pin(&mut selection.end);
                    }
                    if let Some(point) = &mut saved_point {
                        keep_pin(point);
                    }
                    if old.id == old_cursor.row {
                        if !tmux && !blank_row {
                            used = used.max(old_cursor.col + 1);
                        }
                        wanted.push(old_cursor.col);
                    }
                    if old.semantic != SemanticContent::Output {
                        used = used.max(1);
                    }
                    if used == 0 && old.wrap_continuation && !blank_row {
                        continue;
                    }
                    let graphics_start = graphics_points.partition_point(|p| p.0 < old.id);
                    wanted.extend(
                        graphics_points[graphics_start..]
                            .iter()
                            .take_while(|p| p.0 == old.id)
                            .map(|p| p.1),
                    );
                    let shell_start = shell_points.partition_point(|p| p.0 < old.id);
                    wanted.extend(
                        shell_points[shell_start..]
                            .iter()
                            .take_while(|p| p.0 == old.id)
                            .map(|p| p.1),
                    );
                    if tmux {
                        wanted.push(0);
                    }
                    if blank_row {
                        // The shell redraws this row at its original height after SIGWINCH.
                        line.semantic = old.semantic;
                        if used > 0 || !wanted.is_empty() {
                            self.ensure_reflow_row(
                                &output,
                                line,
                                capacity,
                                &mut spare,
                                &mut exposed_rows,
                            );
                            self.apply_reflow_row(line);
                            written_rows = output.len() + 1;
                        }
                        for &col in &wanted {
                            map.insert(
                                (old.id, col),
                                GridPoint {
                                    row: line.id,
                                    col: col.min(cols - 1),
                                },
                            );
                        }
                        output.push(line);
                        line = self.reflow_row_state();
                        continue;
                    }
                    wanted.sort_unstable();
                    wanted.dedup();
                    let mut next_point = 0;
                    let mut record = |old_col, point| {
                        if wanted.get(next_point) == Some(&old_col) {
                            map.insert((old.id, old_col), point);
                            next_point += 1;
                        }
                    };
                    if !old.wrap_continuation || x == 0 || line.semantic == SemanticContent::Output
                    {
                        line.semantic = old.semantic;
                    }
                    if used > 0 {
                        self.ensure_reflow_row(
                            &output,
                            line,
                            capacity,
                            &mut spare,
                            &mut exposed_rows,
                        );
                    }
                    let mut wide_tail = None;
                    let bulk_copy = wanted.is_empty()
                        && !source_page.headers[source_row]
                            .has(RowHeader::PLACEHOLDER | RowHeader::TEXT_SPANS);
                    let mut cells = old.cells.iter().take(used).enumerate();
                    while let Some((old_col, cell)) = cells.next() {
                        if cell.width() == 0 {
                            record(
                                old_col,
                                wide_tail.unwrap_or(GridPoint {
                                    row: line.id,
                                    col: x.saturating_sub(1),
                                }),
                            );
                            continue;
                        }
                        if cell.spacer_head() {
                            record(
                                old_col,
                                GridPoint {
                                    row: line.id,
                                    col: x.min(cols - 1),
                                },
                            );
                            continue;
                        }
                        let span = old.cell_span(old_col);
                        let tab = if span.explicit {
                            0
                        } else {
                            old.style(old_col).tmux_tab.max(0) as usize
                        };
                        let width = if span.explicit {
                            usize::from(span.width)
                        } else if tab != 0 {
                            tab
                        } else {
                            usize::from(cell.width()).min(cols)
                        };
                        if span.explicit && width > cols {
                            for offset in 0..width {
                                record(
                                    old_col + offset,
                                    GridPoint {
                                        row: line.id,
                                        col: x.min(cols - 1),
                                    },
                                );
                            }
                            if width > 1 {
                                cells.nth(width - 2);
                            }
                            continue;
                        }
                        let mut spacer = None;
                        if x + width > cols {
                            if tab == 0 && (width == 2 || span.explicit) && x < cols {
                                let (index, row) = self.pages.locate_from_end(0);
                                let page = &mut self.pages.pages[index];
                                for gap in x..cols {
                                    let slot = page.slot(row, gap);
                                    page.cells[slot].set_spacer_head(true);
                                }
                                page.mark_row(row);
                                spacer = Some(GridPoint {
                                    row: line.id,
                                    col: x,
                                });
                            }
                            line.wrapped = true;
                            self.apply_reflow_row(line);
                            output.push(line);
                            line = self.reflow_row_state();
                            line.semantic = match old.semantic {
                                SemanticContent::Prompt => SemanticContent::Input,
                                semantic => semantic,
                            };
                            line.continuation = true;
                            x = 0;
                            self.ensure_reflow_row(
                                &output,
                                line,
                                capacity,
                                &mut spare,
                                &mut exposed_rows,
                            );
                        }
                        if span.explicit {
                            let mut parts = Vec::with_capacity(width);
                            for offset in 0..width {
                                record(
                                    old_col + offset,
                                    GridPoint {
                                        row: line.id,
                                        col: x + offset,
                                    },
                                );
                                let mut copy = old.copy_cell(old_col + offset);
                                parts.push(copy.span.take().unwrap());
                                let _ = self.install_cell(output.len(), x + offset, copy, true);
                            }
                            let (index, row) = self.pages.locate_from_end(0);
                            for (offset, part) in parts.into_iter().enumerate() {
                                self.pages.pages[index].set_span_part(row, x + offset, part);
                            }
                            if width > 1 {
                                cells.nth(width - 2);
                            }
                            x += width;
                            continue;
                        }
                        if tab != 0 {
                            for offset in 0..tab {
                                record(
                                    old_col + offset,
                                    GridPoint {
                                        row: line.id,
                                        col: x + offset,
                                    },
                                );
                                let copy = old.copy_cell(old_col + offset);
                                let _ = self.install_cell(output.len(), x + offset, copy, true);
                            }
                            if tab > 1 {
                                cells.nth(tab - 2);
                            }
                            x += tab;
                            continue;
                        }
                        if bulk_copy && !cell.has_hyperlink() {
                            let start = old.offset + old_col;
                            let end = start + (used - old_col).min(cols - x);
                            let count = self.copy_reflow_runs(
                                &source_page,
                                start..end,
                                x,
                                &mut style_cache,
                            );
                            if count > 0 {
                                if count > 1 {
                                    cells.nth(count - 2);
                                }
                                x += count;
                                continue;
                            }
                        }
                        record(
                            old_col,
                            spacer.unwrap_or(GridPoint {
                                row: line.id,
                                col: x,
                            }),
                        );
                        if unmanaged {
                            // Reflow writes each fresh destination slot once.
                            let mut copy = *cell;
                            if cols == 1 && copy.width() == 2 {
                                copy.set_codepoint(None);
                            }
                            copy.set_width(width as u8);
                            let page = self.pages.pages.back_mut().unwrap();
                            let row = usize::from(page.rows) - 1;
                            let slot = page.slot(row, x);
                            page.cells[slot] = copy;
                            if width == 2 {
                                copy.set_codepoint(None);
                                copy.set_width(0);
                                page.cells[slot + 1] = copy;
                            }
                            page.mark_cell(row, page.cells[slot]);
                        } else {
                            let mut copy = old.copy_cell(old_col);
                            let source_link = copy.link_id;
                            if cols == 1 && copy.cell.width() == 2 {
                                copy.cell.set_codepoint(None);
                                copy.text = None;
                            }
                            copy.cell.set_width(width as u8);
                            let _ = self.install_cell(output.len(), x, copy, true);
                            if width == 2 {
                                let page = self.pages.pages.back().unwrap();
                                let mut tail = page.row(usize::from(page.rows) - 1).copy_cell(x);
                                tail.cell.set_codepoint(None);
                                tail.cell.set_width(0);
                                tail.text = None;
                                tail.link_id = source_link;
                                let _ = self.install_cell(output.len(), x + 1, tail, true);
                            }
                        }
                        wide_tail = Some(GridPoint {
                            row: line.id,
                            col: (x + 1).min(cols - 1),
                        });
                        x += width;
                    }
                    for old_col in wanted.iter().copied().filter(|&col| {
                        col >= used
                            && (col < old.cells.len()
                                || shell_points.binary_search(&(old.id, col)).is_ok()
                                || tmux && graphics_points.binary_search(&(old.id, col)).is_ok())
                    }) {
                        let image_anchor = shell_points.binary_search(&(old.id, old_col)).is_ok()
                            || tmux && graphics_points.binary_search(&(old.id, old_col)).is_ok();
                        map.insert(
                            (old.id, old_col),
                            GridPoint {
                                row: line.id,
                                col: if image_anchor {
                                    x + old_col - used
                                } else {
                                    (x + old_col - used).min(cols - 1)
                                },
                            },
                        );
                    }
                    if used > 0 {
                        written_rows = output.len() + 1;
                    }
                    if !old.wrapped {
                        if output.len() < exposed_rows {
                            self.apply_reflow_row(line);
                        }
                        output.push(line);
                        line = self.reflow_row_state();
                        x = 0;
                    }
                }
                // Keep at most one exhausted source allocation for the next destination page.
                spare = Some(source_page);
            }
            // Padding can prune history, so publish payload charges first.
            for page in &mut self.pages.pages {
                page.refresh_charge();
            }
            if output.len() < written_rows {
                self.apply_reflow_row(line);
                output.push(line);
            }
            if let Some(p) = map.get(&(old_cursor.row, old_cursor.col)) {
                mapped_cursor = *p;
            }
            saved_point = saved_point.and_then(|p| map.get(&(p.row, p.col)).copied());
            self.viewport_pin = self
                .viewport_pin
                .and_then(|p| map.get(&(p.row, p.col)).copied());
            for point in self.tracked.0.values_mut() {
                *point = point.and_then(|p| map.get(&(p.row, p.col)).copied());
            }
            self.selection = self.selection.and_then(|s| {
                Some(Selection {
                    start: *map.get(&(s.start.row, s.start.col))?,
                    end: *map.get(&(s.end.row, s.end.col))?,
                    rectangular: s.rectangular,
                })
            });
            self.graphics.reflow(&map);
            self.reflow_tmux_shell(&map, &shell_rows);
            self.tmux_row_times = row_times
                .into_iter()
                .filter_map(|(row, time)| {
                    map.get(&(row, 0))
                        .filter(|p| p.col == 0)
                        .map(|p| (p.row, time))
                })
                .collect();
            self.tmux_row_flags = row_flags
                .into_iter()
                .filter_map(|(row, flags)| map.get(&(row, 0)).map(|p| (p.row, flags)))
                .fold(Default::default(), |mut flags, (row, value)| {
                    *flags.entry(row).or_default() |= value;
                    flags
                });
            output.truncate(written_rows);
            if self.pages.total_rows() > output.len() {
                self.pages.truncate(output.len());
            }
            while self.pages.total_rows() < height {
                let id = self.next_row_id();
                self.grow_row(id, Color::Default, height);
            }
            if let Some(capture) = capture {
                self.install_reflow_capture_metadata(capture);
            }
            let start = self.pages.total_rows() - height;
            if !tmux
                && let Some(cursor_index) = self
                    .rows()
                    .position(|row| row.id == mapped_cursor.row)
                    .map(|i| start + i)
            {
                let wrapped = self
                    .rows()
                    .take(cursor_index - start + 1)
                    .filter(|r| r.wrap_continuation)
                    .count();
                let remaining = height.saturating_sub(through_cursor);
                let current = self.pages.total_rows() - cursor_index - 1;
                let grow = remaining
                    .saturating_sub(wrapped.saturating_sub(old_wrapped))
                    .saturating_sub(current);
                for _ in 0..grow {
                    let id = self.next_row_id();
                    self.grow_row(id, Color::Default, height);
                }
            }
        } else if cols != old_cols {
            self.resize_columns(cols);
            mapped_cursor.col = mapped_cursor.col.min(cols - 1);
            if let Some(point) = &mut self.viewport_pin {
                point.col = point.col.min(cols - 1);
            }
        }
        if !height_first {
            self.resize_height(cols, old_rows, rows, mapped_cursor, saved_point, tmux);
        }
        self.height = rows;
        if (cols == old_cols || !reflow)
            && let Some(start) = prompt_start.and_then(|id| self.row_index_by_id(id))
        {
            self.clear_prompt_for_redraw(start, prompt_redraw);
        }
        while self.pages.total_rows() < rows {
            let id = self.next_row_id();
            self.grow_row(id, Color::Default, rows);
        }
        let history_len = self.history_len();
        if let Some(history) = &mut self.tmux_history {
            history.scrolled = history.scrolled.min(history_len);
        }
        let start = self.history_len();
        let cursor_index = self
            .rows()
            .position(|row| row.id == mapped_cursor.row)
            .map(|i| start + i);
        self.cursor.row = cursor_index
            .unwrap_or(start)
            .saturating_sub(start)
            .min(rows - 1);
        self.cursor.col = mapped_cursor.col.min(cols - 1);
        if cursor_index.is_none_or(|i| i < start) {
            self.cursor.col = 0;
        }
        if self.cursor.pending_wrap && self.cursor.col != cols - 1 {
            self.cursor.pending_wrap = false;
            self.cursor.col += 1;
        }
        let saved_location = saved_point.and_then(|p| {
            self.rows()
                .position(|r| r.id == p.row)
                .map(|i| (start + i, p))
        });
        if let Some(saved) = &mut self.saved_cursor {
            if let Some((index, point)) = saved_location {
                saved.cursor.row = index - start;
                saved.cursor.col = point.col.min(cols - 1);
                if saved.cursor.pending_wrap && saved.cursor.col != cols - 1 {
                    saved.cursor.pending_wrap = false;
                    saved.cursor.col += 1;
                }
            } else {
                saved.cursor.row = 0;
                saved.cursor.col = 0;
                saved.cursor.pending_wrap = false;
            }
        }
        self.cursor.col = self
            .cursor
            .col
            .min(self.row(self.cursor.row).cells.len() - 1);
        if self.limits.bytes == Some(0) || self.memory_limit == Some(0) {
            self.clear_history();
        } else {
            let removed = self.pages.prune(
                rows,
                ScrollbackLimits {
                    bytes: None,
                    ..self.effective_limits()
                },
                self.memory_limit,
            );
            self.discard_ids(removed);
        }
        self.viewport_offset = self.viewport_offset.min(self.history_len());
        if viewport_pinned && let Some(point) = self.viewport_pin {
            let index = self.all_rows().position(|row| row.id == point.row);
            if let Some(index) = index {
                self.viewport_offset = self.history_len().saturating_sub(index);
                self.viewport_pin_column = if self.viewport_offset > 0 {
                    point.col.min(cols - 1)
                } else {
                    0
                };
            } else {
                self.viewport_offset = self.history_len();
                self.viewport_pin_column = 0;
            }
        } else if viewport_at_top {
            self.viewport_offset = self.history_len();
            self.viewport_pin_column = 0;
        }
        self.renew_cursor_implicit_link();
    }

    fn resize_height(
        &mut self,
        cols: usize,
        old_rows: usize,
        rows: usize,
        cursor: GridPoint,
        saved: Option<GridPoint>,
        tmux: bool,
    ) {
        if tmux {
            self.resize_tmux_height(cols, old_rows, rows, cursor);
            return;
        }
        let mut trim = old_rows.saturating_sub(rows);
        while trim > 0
            && self.pages.total_rows() > rows
            && self.all_rows().next_back().is_some_and(|r| {
                r.id != cursor.row
                    && saved.is_none_or(|p| p.row != r.id)
                    && self.viewport_pin.is_none_or(|p| p.row != r.id)
                    && !self
                        .tracked
                        .0
                        .values()
                        .any(|p| p.is_some_and(|p| p.row == r.id))
                    && (r.blank || !Cell::has_text_any(r.cells))
            })
        {
            self.pages.truncate(self.pages.total_rows() - 1);
            trim -= 1;
        }
        self.height = rows;
        self.columns = cols;
        if rows > old_rows && self.cursor.row < old_rows - 1 {
            for _ in 0..rows - old_rows {
                let id = self.next_row_id();
                self.grow_row(id, Color::Default, rows);
            }
        }
        while self.pages.total_rows() < rows {
            let id = self.next_row_id();
            self.grow_row(id, Color::Default, rows);
        }
    }

    fn resize_tmux_height(&mut self, cols: usize, old_rows: usize, rows: usize, cursor: GridPoint) {
        let history = self.history_len();
        let enabled = self.history_enabled();
        if rows < old_rows {
            let cursor = self
                .all_rows()
                .position(|row| row.id == cursor.row)
                .unwrap_or(history)
                .saturating_sub(history);
            let bottom = (old_rows - 1).saturating_sub(cursor).min(old_rows - rows);
            let ids = self
                .all_rows()
                .skip(self.pages.total_rows() - bottom)
                .map(|row| row.id)
                .collect();
            self.pages.truncate(self.pages.total_rows() - bottom);
            self.discard_ids(ids);
            let remaining = old_rows - rows - bottom;
            if enabled {
                if let Some(history) = &mut self.tmux_history {
                    history.scrolled += remaining;
                }
            } else {
                for _ in 0..remaining {
                    let removed = self.physical_row(history).id;
                    let blank = self.next_row_id();
                    self.rotate_rows(
                        history,
                        self.pages.total_rows() - 1,
                        true,
                        blank,
                        Color::Default,
                        usize::MAX,
                    );
                    self.pages.truncate(self.pages.total_rows() - 1);
                    self.discard_row(removed);
                }
            }
        }
        self.height = rows;
        self.columns = cols;
        if rows > old_rows {
            let available = if enabled {
                self.tmux_history
                    .map_or(history, |h| h.scrolled)
                    .min(history)
                    .min(rows - old_rows)
            } else {
                0
            };
            if let Some(history) = &mut self.tmux_history {
                history.scrolled -= available;
            }
            for _ in 0..rows - old_rows - available {
                let id = self.next_row_id();
                self.grow_row(id, Color::Default, rows);
            }
        }
    }

    fn resize_columns(&mut self, columns: usize) {
        // Non-reflow resizes discard cells past the new physical row width.
        for (used, _) in self.tmux_capture_rows.values_mut() {
            *used = (*used).min(columns);
        }
        let mut old = std::mem::take(&mut self.pages);
        let mut spare = None;
        while let Some(mut page) = old.pages.pop_front() {
            let spacer = (0..usize::from(page.rows))
                .any(|r| page.row_cells(r).last().is_some_and(|c| c.spacer_head()));
            if columns <= usize::from(page.columns)
                || columns <= usize::from(page.capacity.cols) && !spacer
            {
                for row in 0..usize::from(page.rows) {
                    let start = page.slot(row, 0);
                    for col in columns..usize::from(page.columns) {
                        page.clear_cell(start + col, Color::Default);
                    }
                }
                page.columns = columns as u16;
                for row in 0..usize::from(page.rows) {
                    page.repair_wide(row, Color::Default);
                }
                page.refresh_charge();
                self.pages.push(page);
            } else {
                let capacity = page.adjusted_capacity(columns as u16, false);
                for row in 0..usize::from(page.rows) {
                    let mut copy = RowCopy::from_view(page.row(row));
                    copy.wrapped = false;
                    copy.wrap_continuation = false;
                    let absolute = self.pages.total_rows();
                    self.reflow_expose(capacity, copy.id, &mut spare);
                    self.install_row(absolute, copy, usize::MAX);
                    let (index, row) = self.locate(absolute);
                    self.pages.pages[index].repair_wide(row, Color::Default);
                }
                spare = Some(page);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Terminal, snapshot};

    #[test]
    fn height_reduction_clamps_live_and_saved_cursors_pushed_into_history() {
        for width in [4, 8, 16] {
            let mut terminal = Terminal::new(8, 4, 100);
            terminal.feed(b"abcdefgh\x1b7\r\nijklmnop\r\nqrstuvwx\r\nyz012345\x1b[2;5H");
            let saved = &terminal.screen().saved_cursor.as_ref().unwrap().cursor;
            assert!(saved.pending_wrap);
            terminal.resize(width, 2);
            let screen = terminal.screen();
            assert_eq!(screen.history_len(), if width == 4 { 6 } else { 2 });
            assert_eq!((screen.cursor.row, screen.cursor.col), (0, 0));
            terminal.restore_cursor();
            let cursor = &terminal.screen().cursor;
            assert_eq!((cursor.row, cursor.col), (0, 0));
            assert!(!cursor.pending_wrap);
        }
    }

    #[test]
    fn reflow_runs_resume_after_partial_copy_and_scalar_fallback() {
        for limited_styles in [false, true] {
            let mut source = Terminal::new(8, 1, 0);
            source.feed(b"\x1b[31mab\x1b[0m-\x1b[32mcd");
            source.feed(if limited_styles {
                "\x1b[34me\u{301}f".as_bytes()
            } else {
                "\x1b[0me\u{301}f".as_bytes()
            });
            let source_page = &source.screen().pages.pages[0];
            let start = source_page.slot(0, 0);
            let mut screen = Screen::new(8, 1, ScrollbackLimits::NONE);
            screen.pages = PageList::default();
            screen.pages.append(
                crate::PageCapacity {
                    cols: 8,
                    rows: 1,
                    // Four buckets admit only two nondefault styles.
                    styles: if limited_styles { 4 } else { 128 },
                    grapheme_bytes: if limited_styles { 4096 } else { 0 },
                    ..crate::PageCapacity::STANDARD
                },
                1,
            );
            let mut cache = None;
            assert_eq!(
                screen.copy_reflow_runs(source_page, start..start + 7, 0, &mut cache),
                5
            );
            assert_eq!(screen.pages.pages[0].graphemes.used_bytes(), 0);
            assert!(screen.row(0).cells[5..].iter().all(|c| c.bits() == 0));
            screen
                .install_cell(0, 5, source_page.row(0).copy_cell(5), true)
                .unwrap();
            assert_eq!(
                screen.copy_reflow_runs(source_page, start + 6..start + 7, 6, &mut cache),
                1,
            );
            let expected = source_page.row(0);
            let row = screen.row(0);
            for col in 0..8 {
                assert_eq!(row.text(col).as_str(), expected.text(col).as_str());
                assert_eq!(row.style(col), expected.style(col));
            }
            let page = &screen.pages.pages[0];
            for (id, _) in page.styles.iter() {
                assert_eq!(page.styles.reference_count(id), 2);
            }
        }
    }

    #[test]
    fn reflow_style_cache_follows_resource_relocation() {
        let mut source = Terminal::new(8, 2, 0);
        source.feed(b"\x1b[31mx");
        let source_page = &source.screen().pages.pages[0];
        let start = source_page.slot(0, 0);

        for split in [false, true] {
            let mut screen = Screen::new(8, 2, ScrollbackLimits::NONE);
            screen.set_cell_style(
                0,
                0,
                Style {
                    foreground: Color::Indexed(2),
                    ..Style::default()
                },
            );
            let mut cache = None;
            assert_eq!(
                screen.copy_reflow_runs(source_page, start..start + 1, 0, &mut cache),
                1
            );
            assert_eq!(cache.unwrap().destination, 2);

            // Both operations renumber the copied style; only splitting also
            // changes its owner. Neither may reuse the cached destination ID.
            if split {
                screen.split_resource_page(1).unwrap();
            } else {
                let page = &mut screen.pages.pages[0];
                page.clear_cell(page.slot(0, 0), Color::Default);
                page.rebuild(None).unwrap();
            }

            let page = screen.pages.pages.back().unwrap();
            assert_eq!(page.row(usize::from(page.rows) - 1).cells[0].style_id(), 1);
            assert_eq!(
                screen.copy_reflow_runs(source_page, start..start + 1, 1, &mut cache),
                1
            );
            let page = screen.pages.pages.back().unwrap();
            let row = page.row(usize::from(page.rows) - 1);
            for col in 0..2 {
                assert_eq!(row.cells[col].codepoint(), Some('x'));
                assert_eq!(row.style(col).foreground, Color::Indexed(1));
            }
            assert_eq!(page.styles.reference_count(1), 2);
        }
    }

    #[test]
    fn unmanaged_reflow_matches_resource_copying() {
        let mut source = Terminal::new(17, 4, 400);
        source.feed(b"\x1b[?2027h");
        for _ in 0..8 {
            source.feed("abcdefghijklmnopqr\r\nabc界界xyz\r\n".as_bytes());
            source.feed(b"\x1b[44m\x1b[2K\x1b[0m\r\n");
            source.feed("\x1b[31mstyled\x1b[0m a\u{301}👩\u{200d}💻\r\n".as_bytes());
        }
        for width in [1, 2, 3, 8, 32] {
            let mut actual = source.clone();
            let mut reference = source.clone();
            for target in [width, 17] {
                // Conservative hints force the existing resource-copy path.
                for page in &mut reference.screen_mut().pages.pages {
                    for header in &mut page.headers[..usize::from(page.rows)] {
                        header.set(RowHeader::STYLED, true);
                    }
                }
                actual.resize(target, 4);
                reference.resize(target, 4);
                assert_eq!(
                    snapshot::encode_to_vec(&actual).unwrap(),
                    snapshot::encode_to_vec(&reference).unwrap(),
                    "width={width}, target={target}",
                );
            }
        }
    }
}
