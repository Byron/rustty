//! A movable hierarchy and its compact breadcrumb.
use crate::{
    outliner::{Expansion, Row, SearchResult, Target, Zoom, has_children, pinned_paths},
    presentation::TabAccent,
    workspace::Id,
};
use egui::{Color32, FontId, Pos2, Rect, Sense, Stroke, Vec2};
use rustty::vt::agent::State as AgentState;

pub mod hover;
mod icons;
use std::{collections::HashMap, ops::Range};

const ROW_HEIGHT: f32 = 30.0;
const ICON_SIZE: f32 = 20.0;
const AGENT_ICON_SIZE: f32 = 16.0;
const AGENT_FILTER_SIZE: f32 = 22.0;
const AGENT_FILTER_GAP: f32 = 4.0;
const AGENT_STATES: [AgentState; 7] = [
    AgentState::NeedsInput,
    AgentState::Working,
    AgentState::Done,
    AgentState::Idle,
    AgentState::Error,
    AgentState::Paused,
    AgentState::Unknown,
];
const CRUMB_PADDING: f32 = 6.0;
const CRUMB_ICON_GAP: f32 = 6.0;
const SIBLING_ICON_PADDING: f32 = 2.0;
const CRUMB_HEIGHT: f32 = 26.0;
const INDENT: f32 = 18.0;
pub const TMUXX_TAG_WIDTH: f32 = 44.0;
#[cfg(target_os = "windows")]
pub const BOLD_UI_FONT: &str = "system-ui-bold";

pub fn tmuxx_tag_width(ui: &egui::Ui, label: &str, max_width: f32) -> f32 {
    let text_width = ui
        .painter()
        .layout_no_wrap(
            label.to_owned(),
            FontId::proportional(11.0),
            ui.visuals().text_color(),
        )
        .size()
        .x;
    (text_width + 12.0)
        .clamp(TMUXX_TAG_WIDTH, 220.0)
        .min(max_width.max(0.0))
}

pub fn tmuxx_tag(ui: &mut egui::Ui, label: &str, tooltip: &str, width: f32) {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, 18.0), Sense::hover());
    paint_tmuxx_tag(ui.painter(), rect, ui.visuals().text_color(), label);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, tooltip));
    response.on_hover_text(tooltip);
}

fn paint_tmuxx_tag(painter: &egui::Painter, rect: Rect, color: Color32, label: &str) {
    painter.rect_stroke(
        rect,
        3,
        Stroke::new(1.0, color.gamma_multiply(0.65)),
        egui::StrokeKind::Inside,
    );
    let mut job = egui::text::LayoutJob::simple_singleline(
        label.to_owned(),
        FontId::proportional(11.0),
        color,
    );
    job.wrap.max_width = (rect.width() - 12.0).max(0.0);
    job.wrap.max_rows = 1;
    let galley = painter.layout_job(job);
    painter
        .with_clip_rect(rect.intersect(painter.clip_rect()))
        .galley(rect.center() - galley.size() / 2.0, galley, color);
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Output {
    pub selected: Option<Target>,
    /// Change the focused panel while keeping keyboard input in the Outliner.
    pub preview: Option<Target>,
    /// The navigation item under the pointer, independent of the preview modifier.
    pub hovered: Option<Target>,
    pub reorder: Option<(Id, Option<Id>)>,
    pub unpin: Option<Id>,
}

#[derive(Default)]
pub struct SearchState {
    pub open: bool,
    pub query: String,
    pub agents_only: bool,
    agent_states: Vec<AgentState>,
    selected_pane: Option<Id>,
    request_focus: bool,
}

impl SearchState {
    pub fn start(&mut self) {
        self.open = true;
        self.query.clear();
        self.selected_pane = None;
        self.request_focus = true;
    }

    pub fn focus(&mut self) {
        self.request_focus = self.open;
    }

    fn close(&mut self) {
        self.open = false;
        self.query.clear();
        self.selected_pane = None;
        self.request_focus = false;
    }

    fn footer(&mut self, ui: &mut egui::Ui) -> (bool, bool, Vec<egui::Key>) {
        if !self.open {
            return (false, false, Vec::new());
        }
        let mut navigation = Vec::new();
        let accept = ui.input_mut(|input| {
            input.events.retain(|event| {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = event
                    && matches!(key, egui::Key::N | egui::Key::P)
                    && modifiers.matches_logically(egui::Modifiers::CTRL)
                {
                    navigation.push(*key);
                    false
                } else {
                    true
                }
            });
            input.consume_key(egui::Modifiers::NONE, egui::Key::Enter)
                | input.consume_key(egui::Modifiers::NONE, egui::Key::Escape)
                | input.consume_key(egui::Modifiers::CTRL, egui::Key::OpenBracket)
        });
        let available = ui.available_rect_before_wrap();
        let footer = Rect::from_min_max(
            Pos2::new(
                available.left(),
                (available.bottom() - 34.0).max(available.top()),
            ),
            available.max,
        );
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .id_salt("outliner-search-footer")
                .max_rect(footer),
        );
        child.painter().hline(
            footer.x_range(),
            footer.top(),
            child.visuals().widgets.noninteractive.bg_stroke,
        );
        let field_id = egui::Id::new("outliner-search-query");
        if self.request_focus || accept || !navigation.is_empty() {
            child.memory_mut(|memory| memory.request_focus(field_id));
            if !child.is_sizing_pass() {
                self.request_focus = false;
            }
        }
        let close_rect = Rect::from_min_max(
            Pos2::new(footer.right() - 28.0, footer.top() + 5.0),
            footer.max,
        );
        let field_rect = Rect::from_min_max(
            footer.min + Vec2::new(0.0, 6.0),
            Pos2::new(close_rect.left() - 4.0, footer.bottom()),
        );
        let editor = child.put(
            field_rect,
            egui::TextEdit::singleline(&mut self.query)
                .id(field_id)
                .hint_text("Find panels…"),
        );
        child
            .ctx()
            .accesskit_node_builder(editor.id, |node| node.set_label("Find panels"));
        let close = child.interact(
            close_rect,
            egui::Id::new("outliner-search-close"),
            Sense::click(),
        );
        if close.hovered() || close.has_focus() {
            child
                .painter()
                .rect_filled(close_rect, 3, child.visuals().widgets.hovered.bg_fill);
        }
        child.painter().text(
            close_rect.center(),
            egui::Align2::CENTER_CENTER,
            "×",
            FontId::proportional(18.0),
            child.visuals().text_color(),
        );
        close.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close panel search")
        });
        if close.clicked() {
            self.close();
            ui.ctx().request_repaint();
        }
        close.on_hover_text("Close search");
        let body_bottom = (footer.top() - 4.0).max(available.top());
        ui.set_clip_rect(Rect::from_min_max(
            ui.clip_rect().min,
            Pos2::new(ui.clip_rect().right(), body_bottom),
        ));
        (accept && self.open, editor.changed(), navigation)
    }
}

fn paint_filter_button(
    ui: &egui::Ui,
    response: egui::Response,
    selected: bool,
    label: &str,
) -> Stroke {
    let visuals = ui.style().interact_selectable(&response, selected);
    if selected || response.hovered() || response.has_focus() {
        ui.painter().rect_filled(response.rect, 3, visuals.bg_fill);
        ui.painter().rect_stroke(
            response.rect,
            3,
            visuals.bg_stroke,
            egui::StrokeKind::Inside,
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label)
    });
    response.on_hover_text(label);
    visuals.fg_stroke
}

fn agent_filter_buttons(
    ui: &mut egui::Ui,
    states: &[(AgentState, usize)],
    search: &mut SearchState,
) -> bool {
    let mut changed = false;
    for &(state, count) in states.iter().rev() {
        let label = agent_state_label(state);
        let (_, rect) = ui.allocate_space(Vec2::splat(AGENT_FILTER_SIZE));
        let response = ui.interact(
            rect,
            egui::Id::new(("outliner-agent-state-filter", label)),
            Sense::click(),
        );
        if response.clicked() {
            if let Some(index) = search
                .agent_states
                .iter()
                .position(|&active| active == state)
            {
                search.agent_states.remove(index);
            } else {
                search.agent_states.push(state);
            }
            changed = true;
        }
        let stroke = paint_filter_button(
            ui,
            response,
            search.agent_states.contains(&state),
            &format!("{label} ({count})"),
        );
        let icon = Rect::from_min_size(rect.min + Vec2::new(1.0, 7.0), Vec2::splat(14.0));
        crate::deck::paint_state(ui.painter(), icon, state);
        let badge = if count > 9 {
            "+".to_owned()
        } else {
            count.to_string()
        };
        ui.painter().text(
            rect.right_top() + Vec2::new(-1.0, 1.0),
            egui::Align2::RIGHT_TOP,
            badge,
            FontId::proportional(10.0),
            stroke.color,
        );
    }

    let (_, rect) = ui.allocate_space(Vec2::splat(AGENT_FILTER_SIZE));
    let response = ui.interact(rect, egui::Id::new("outliner-agent-filter"), Sense::click());
    if response.clicked() {
        search.agents_only = !search.agents_only;
        changed = true;
    }
    let stroke = paint_filter_button(
        ui,
        response,
        search.agents_only,
        "Show only panels with agents",
    );
    let icon = rect.shrink(5.0);
    let center = icon.center();
    ui.painter().add(egui::Shape::closed_line(
        vec![
            icon.left_top(),
            icon.right_top(),
            Pos2::new(center.x + 2.0, center.y + 1.0),
            Pos2::new(center.x + 2.0, icon.bottom()),
            Pos2::new(center.x - 2.0, icon.bottom()),
            Pos2::new(center.x - 2.0, center.y + 1.0),
        ],
        stroke,
    ));
    changed
}

fn idle_quick_panel(row: &Row) -> bool {
    row.quick && row.agent_state == Some(AgentState::Idle)
}

fn header(
    ui: &mut egui::Ui,
    rows: &[Row],
    pinned: bool,
    search: &mut SearchState,
    keep_open: &mut bool,
) -> bool {
    let states: Vec<_> = AGENT_STATES
        .into_iter()
        .filter_map(|state| {
            let count = rows
                .iter()
                .filter(|row| row.agent_state == Some(state) && !idle_quick_panel(row))
                .count();
            (count > 0).then_some((state, count))
        })
        .collect();
    let selected_count = search.agent_states.len();
    search
        .agent_states
        .retain(|active| states.iter().any(|(state, _)| state == active));
    let mut changed = search.agent_states.len() != selected_count;
    let visible_states = if search.agents_only {
        states.as_slice()
    } else {
        &[]
    };
    let controls_width =
        AGENT_FILTER_SIZE + visible_states.len() as f32 * (AGENT_FILTER_SIZE + AGENT_FILTER_GAP);

    let modifier = if cfg!(target_os = "macos") {
        "Cmd"
    } else {
        "Ctrl"
    };
    let active = ui.input(|input| input.modifiers.command);
    let label = if active { "preview" } else { "hover" };
    let hint = format!("{modifier}: {label}");
    let small_font = egui::TextStyle::Small.resolve(ui.style());
    let text_width = |text: &str| {
        ui.painter()
            .layout_no_wrap(text.to_owned(), small_font.clone(), Color32::WHITE)
            .size()
            .x
            .ceil()
    };
    let pinned_width = if pinned {
        text_width("Pinned") + ui.spacing().item_spacing.x
    } else {
        0.0
    };
    let keep_open_label = "Keep open";
    let window_controls_width = text_width(&hint)
        + text_width(keep_open_label)
        + 2.0 * ui.spacing().button_padding.x
        + 2.0 * AGENT_FILTER_GAP;
    let labels_fit = controls_width + pinned_width + window_controls_width <= ui.available_width();
    let mut window_controls = |ui: &mut egui::Ui| {
        ui.toggle_value(keep_open, egui::RichText::new(keep_open_label).small())
            .on_hover_text("Keep the Outliner open as a regular window when switching apps");
        ui.label(egui::RichText::new(&hint).small().color(if active {
            ui.visuals().selection.stroke.color
        } else {
            ui.visuals().weak_text_color()
        }))
        .on_hover_text(format!("Hold {modifier} and hover to preview a panel. Release to return to the selected panel. Click to keep the new selection."));
    };
    let layout = egui::Layout::right_to_left(egui::Align::Center);
    if !labels_fit {
        ui.horizontal(|ui| {
            if pinned {
                ui.label(egui::RichText::new("Pinned").small().weak());
            }
            ui.with_layout(layout, &mut window_controls);
        });
    }
    ui.horizontal(|ui| {
        if labels_fit && pinned {
            ui.label(egui::RichText::new("Pinned").small().weak());
        }
        ui.with_layout(layout, |ui| {
            ui.spacing_mut().item_spacing.x = AGENT_FILTER_GAP;
            changed |= agent_filter_buttons(ui, visible_states, search);
            if labels_fit {
                window_controls(ui);
            }
        });
    });
    if changed {
        ui.ctx().request_repaint();
    }
    changed
}

/// A tab's children, with pinned panels kept inside their hierarchy.
pub fn tab_contents(
    ui: &mut egui::Ui,
    rows: &[Row],
    pinned_panes: &[Id],
    platform_accent: [u8; 3],
) -> Option<Target> {
    let bold_font = bold_label_font(ui, 13.0);
    let rows = crate::outliner::pinned_first(rows, pinned_panes);
    let pinned: std::collections::HashSet<_> = pinned_paths(&rows, pinned_panes)
        .into_iter()
        .flatten()
        .map(|row| row.target)
        .collect();
    let expansion_id = ui.id().with("tab-outline-expansion");
    let mut expansion = ui
        .data(|data| data.get_temp::<Expansion>(expansion_id))
        .unwrap_or_default();
    expansion.sync(&rows);
    let mut selected = None;
    egui::ScrollArea::vertical()
        .max_height(ui.available_height())
        .min_scrolled_height(0.0)
        .auto_shrink([false, true])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for index in expansion.visible(&rows) {
                let row = &rows[index];
                let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW_HEIGHT));
                let left =
                    rect.left() + (row.depth as f32 * INDENT).min((rect.width() - 100.0).max(0.0));
                let branch = has_children(&rows, index);
                let selection_rect = if branch {
                    Rect::from_min_max(
                        Pos2::new((left + INDENT).min(rect.right()), rect.top()),
                        rect.max,
                    )
                } else {
                    rect
                };
                let response = ui.interact(
                    selection_rect,
                    ui.id().with(("tab-outline-row", row.target)),
                    Sense::click(),
                );
                let accent = TabAccent::new(row.color, platform_accent);
                let foreground = if row.focused {
                    rgb(accent.foreground)
                } else {
                    ui.visuals().text_color()
                };
                let fill = if row.focused {
                    rgb(accent.background)
                } else if response.hovered() || response.has_focus() {
                    ui.visuals().widgets.hovered.bg_fill
                } else if row.ancestor {
                    rgb(accent.background).gamma_multiply(0.15)
                } else {
                    Color32::TRANSPARENT
                };
                ui.painter().rect_filled(rect, 4, fill);
                if response.has_focus() {
                    ui.painter().rect_stroke(
                        rect.shrink(0.5),
                        4,
                        Stroke::new(1.0, foreground),
                        egui::StrokeKind::Inside,
                    );
                }
                if branch {
                    let bounds = Rect::from_center_size(
                        Pos2::new(left + INDENT / 2.0, rect.center().y),
                        Vec2::splat(INDENT),
                    );
                    let disclosure =
                        ui.interact(bounds, response.id.with("disclosure"), Sense::click());
                    let open = expansion.is_open(row.target);
                    egui::collapsing_header::paint_default_icon(
                        ui,
                        f32::from(open),
                        &disclosure.clone().with_new_rect(bounds.shrink(4.0)),
                    );
                    disclosure.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            ui.is_enabled(),
                            format!(
                                "{} {}",
                                if open { "Collapse" } else { "Expand" },
                                description(row)
                            ),
                        )
                    });
                    ui.ctx()
                        .accesskit_node_builder(disclosure.id, |node| node.set_expanded(open));
                    if disclosure.clicked() {
                        expansion.toggle(&rows, index, ui.input(|input| input.modifiers.shift));
                        ui.ctx().request_repaint();
                    }
                }
                let icon = Rect::from_min_size(
                    Pos2::new(left + INDENT + 3.0, rect.top()),
                    Vec2::new(row_icon_width(row), rect.height()),
                );
                paint_row_icons(ui.painter(), icon, row, foreground);
                let mut label = Rect::from_min_max(
                    Pos2::new(icon.right() + CRUMB_ICON_GAP, rect.top()),
                    rect.max,
                );
                let is_pinned = pinned.contains(&row.target);
                if is_pinned {
                    paint_pin(
                        ui.painter(),
                        Rect::from_center_size(
                            Pos2::new(label.right() - 11.0, rect.center().y),
                            Vec2::splat(14.0),
                        ),
                        foreground,
                    );
                    label.max.x -= 22.0;
                }
                label = paint_working(ui.painter(), label, row.working, foreground);
                label.min.x = label.min.x.min(label.max.x);
                paint_label(
                    ui,
                    (&row.label, &row.metadata_icons),
                    label,
                    label.with_max_x(label.right() - CRUMB_PADDING),
                    foreground,
                    &[],
                    Some((
                        &bold_font,
                        LabelBackground {
                            fill: ui.visuals().window_fill().blend(fill),
                            accent: rgb(accent.background),
                        },
                    )),
                );
                let pin_note = if is_pinned {
                    if branch {
                        " · Contains pinned panels"
                    } else {
                        " · Pinned"
                    }
                } else {
                    ""
                };
                response.widget_info(|| {
                    egui::WidgetInfo::selected(
                        egui::WidgetType::SelectableLabel,
                        ui.is_enabled(),
                        row.focused,
                        format!("{}{pin_note}", description(row)),
                    )
                });
                if response.clicked() {
                    response.surrender_focus();
                    selected = Some(row.target);
                }
                row_tooltip(response, row, pin_note, None);
            }
        });
    if !ui.is_sizing_pass() {
        ui.data_mut(|data| data.insert_temp(expansion_id, expansion));
    }
    selected
}

pub fn contents(
    ui: &mut egui::Ui,
    rows: &[Row],
    pinned_panes: &[Id],
    search: &mut SearchState,
    platform_accent: [u8; 3],
    keep_open: &mut bool,
) -> Output {
    let bold_font = bold_label_font(ui, 13.0);
    ui.spacing_mut().scroll = egui::style::ScrollStyle::solid();
    let (accept, query_changed, navigation) = search.footer(ui);
    let mut paths = pinned_paths(rows, pinned_panes);
    let has_pins = paths
        .iter()
        .any(|path| !search.agents_only || path.last().is_some_and(|row| !idle_quick_panel(row)));
    let filter_changed = header(ui, rows, has_pins, search, keep_open);
    let visible_rows;
    let rows = if search.agents_only && rows.iter().any(idle_quick_panel) {
        paths.retain(|path| path.last().is_some_and(|row| !idle_quick_panel(row)));
        visible_rows = rows
            .iter()
            .filter(|row| !idle_quick_panel(row))
            .cloned()
            .collect::<Vec<_>>();
        visible_rows.as_slice()
    } else {
        rows
    };
    let mut results =
        (search.open || search.agents_only).then(|| crate::outliner::search(rows, &search.query));
    if search.agents_only
        && let Some(results) = &mut results
    {
        results.retain(|result| {
            result
                .path
                .last()
                .and_then(|row| row.agent_state)
                .is_some_and(|state| {
                    search.agent_states.is_empty() || search.agent_states.contains(&state)
                })
        });
        results.sort_by_key(|result| {
            let state = result.path.last().and_then(|row| row.agent_state);
            match state {
                Some(AgentState::NeedsInput | AgentState::Error) => 0,
                Some(AgentState::Done) => 1,
                Some(AgentState::Working) => 2,
                Some(AgentState::Paused | AgentState::Unknown) | None => 3,
                Some(AgentState::Idle) => 4,
            }
        });
    }
    let searching = search.open || search.agents_only;
    let filtered_rows = results.as_deref().map(|results| {
        crate::outliner::search_rows(
            results,
            search.agents_only || !search.query.trim().is_empty(),
        )
    });
    let tree = filtered_rows.as_deref().unwrap_or(rows);
    let matches: HashMap<_, _> = results
        .as_deref()
        .unwrap_or_default()
        .iter()
        .filter_map(|result| Some((result.path.last()?.target, result)))
        .collect();
    let expansion_id = ui.id().with(if searching {
        "outliner-filtered-expansion"
    } else {
        "outliner-expansion"
    });
    let mut expansion = ui
        .data(|data| data.get_temp::<Expansion>(expansion_id))
        .unwrap_or_else(|| {
            if searching {
                Expansion::expanded()
            } else {
                Expansion::default()
            }
        });
    let changed = expansion.sync(rows);
    let visible = expansion.visible(tree);
    let panes: Vec<_> = visible
        .iter()
        .filter_map(|&index| match tree[index].target {
            target @ Target::Pane { pane, .. } if searching => Some((pane, target)),
            _ => None,
        })
        .collect();
    let previous = search.selected_pane;
    if search
        .selected_pane
        .is_some_and(|selected| !panes.iter().any(|(pane, _)| *pane == selected))
    {
        search.selected_pane = None;
    }
    if !panes.is_empty() {
        for key in navigation {
            let current = panes
                .iter()
                .position(|(pane, _)| Some(*pane) == search.selected_pane);
            let next = if key == egui::Key::N {
                current.map_or(0, |index| (index + 1) % panes.len())
            } else {
                current.map_or(panes.len() - 1, |index| {
                    (index + panes.len() - 1) % panes.len()
                })
            };
            search.selected_pane = Some(panes[next].0);
        }
    }
    let selection_changed = search.selected_pane != previous;
    let selected_target = panes
        .iter()
        .find(|(pane, _)| Some(*pane) == search.selected_pane)
        .map(|(_, target)| *target);
    let statuses = if searching || !paths.is_empty() {
        panel_status_groups(rows)
    } else {
        HashMap::new()
    };
    let mut focus = Output::default();
    if searching
        && !visible.iter().any(|&index| {
            let row = &tree[index];
            row.focused
                || row.ancestor
                || matches
                    .get(&row.target)
                    .is_some_and(|result| focused_quad(&result.path[row.depth..]).is_some())
        })
    {
        focus = focused_panel(ui, rows, &paths, platform_accent, &statuses);
    }
    let mut output = pins(ui, &paths, pinned_panes, platform_accent, &statuses);
    output.selected = output.selected.or(focus.selected);
    output.hovered = output.hovered.or(focus.hovered);
    if selection_changed && !accept {
        output.preview = selected_target;
    }
    if searching {
        let results = search_results(
            ui,
            (tree, &visible),
            &mut expansion,
            &matches,
            (
                search.selected_pane,
                query_changed || selection_changed || filter_changed,
            ),
            platform_accent,
            &statuses,
        );
        if let Some(Target::Pane { pane, .. }) = results.selected {
            search.selected_pane = panes
                .iter()
                .any(|(visible, _)| *visible == pane)
                .then_some(pane);
            ui.ctx().request_repaint();
        }
        output.selected = results.selected.or(output.selected);
        output.hovered = results.hovered.or(output.hovered);
    } else {
        let focus = visible
            .iter()
            .rev()
            .copied()
            .find(|&index| rows[index].focused || rows[index].ancestor);
        egui::ScrollArea::vertical()
        .id_salt("outliner-rows")
        .max_height(ui.available_rect_before_wrap().intersect(ui.clip_rect()).height())
        .min_scrolled_height(0.0)
        .auto_shrink([false, false])
        .animated(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            for index in visible {
                let row = &rows[index];
                let pinned = matches!(row.target, Target::Pane { pane, .. } if pinned_panes.contains(&pane));
                let response = paint_tree_row(
                    ui, rows, index, &mut expansion, pinned,
                    TabAccent::new(row.color, platform_accent), &bold_font,
                );
                if (changed || selection_changed) && focus == Some(index)
                    && !ui.input(|input| input.modifiers.command)
                {
                    response.scroll_to_me(None);
                }
                if response.clicked() {
                    response.surrender_focus();
                    output.selected = Some(row.target);
                }
                if response.hovered() {
                    output.hovered = Some(row.target);
                }
                row_tooltip(response, row, "", row.tmuxx.as_deref());
            }
        });
    }
    if !ui.is_sizing_pass() {
        ui.data_mut(|data| data.insert_temp(expansion_id, expansion));
    }
    if accept {
        output.selected = selected_target;
        search.close();
        ui.ctx().request_repaint();
    }
    if output.selected.is_some() {
        output.preview = None;
    }
    if ui.input(|input| input.pointer.hover_pos().is_none()) {
        output.hovered = None;
    }
    output
}

fn paint_tree_row(
    ui: &mut egui::Ui,
    rows: &[Row],
    index: usize,
    expansion: &mut Expansion,
    pinned: bool,
    accent: TabAccent,
    bold_font: &FontId,
) -> egui::Response {
    let row = &rows[index];
    let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW_HEIGHT));
    let left = rect.left() + 7.0 + row.depth as f32 * INDENT;
    let branch = has_children(rows, index);
    let selection_rect = if branch {
        Rect::from_min_max(Pos2::new(left + INDENT, rect.top()), rect.max)
    } else {
        rect
    };
    let response = ui.interact(
        selection_rect,
        egui::Id::new(("outliner-row", row.target)),
        Sense::click(),
    );
    let accent_color = rgb(accent.background);
    let foreground = if row.focused {
        rgb(accent.foreground)
    } else {
        ui.visuals().text_color()
    };
    let fill = if row.focused {
        accent_color
    } else if row.ancestor {
        accent_color.gamma_multiply(0.15)
    } else if response.hovered() {
        ui.visuals().widgets.hovered.bg_fill
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 4, fill);
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.shrink(0.5),
            4,
            Stroke::new(1.0, foreground),
            egui::StrokeKind::Inside,
        );
    }
    if row.ancestor || matches!(row.target, Target::Tab(_)) && row.color.is_some() {
        ui.painter().line_segment(
            [
                Pos2::new(left - 4.0, rect.top() + 6.0),
                Pos2::new(left - 4.0, rect.bottom() - 6.0),
            ],
            Stroke::new(2.0, accent_color),
        );
    }
    if branch {
        let open = expansion.is_open(row.target);
        let bounds = Rect::from_center_size(
            Pos2::new(left + INDENT / 2.0, rect.center().y),
            Vec2::new(INDENT, ROW_HEIGHT),
        );
        let disclosure = ui.interact(
            bounds,
            egui::Id::new(("outliner-disclosure", row.target)),
            Sense::click(),
        );
        let icon = Rect::from_center_size(bounds.center(), Vec2::splat(11.0));
        if disclosure.hovered() || disclosure.has_focus() {
            ui.painter().rect_filled(
                bounds.shrink2(Vec2::new(0.0, 4.0)),
                2,
                ui.visuals().widgets.hovered.bg_fill,
            );
        }
        ui.painter().rect_stroke(
            icon,
            1,
            Stroke::new(1.0, foreground),
            egui::StrokeKind::Inside,
        );
        ui.painter().hline(
            icon.x_range().shrink(3.0),
            icon.center().y,
            Stroke::new(1.0, foreground),
        );
        if !open {
            ui.painter().vline(
                icon.center().x,
                icon.y_range().shrink(3.0),
                Stroke::new(1.0, foreground),
            );
        }
        let verb = if open { "Collapse" } else { "Expand" };
        disclosure.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!("{verb} {}", description(row)),
            )
        });
        ui.ctx()
            .accesskit_node_builder(disclosure.id, |node| node.set_expanded(open));
        if disclosure.clicked() {
            expansion.toggle(rows, index, ui.input(|input| input.modifiers.shift));
            ui.ctx().request_repaint();
        }
        disclosure.on_hover_text(format!(
            "{verb} this level · Shift-click to {verb} all descendants"
        ));
    }
    let left = left + INDENT + 3.0;
    let text_left = if let Some(index) = row.tab_index {
        let shortcut = format!("Cmd+{}", index + 1);
        let galley = ui.painter().layout_no_wrap(
            shortcut,
            FontId::proportional(11.0),
            if row.ancestor {
                accent_color
            } else {
                ui.visuals().weak_text_color()
            },
        );
        let width = galley.size().x;
        ui.painter().galley(
            Pos2::new(left, rect.center().y - galley.size().y / 2.0),
            galley,
            foreground,
        );
        left + width + 10.0
    } else {
        paint_row_icons(
            ui.painter(),
            Rect::from_min_max(Pos2::new(left, rect.top()), rect.max),
            row,
            foreground,
        );
        left + row_icon_width(row) + CRUMB_ICON_GAP
    };
    let mut label_rect = rect;
    if row.tmuxx.is_some() {
        let tag = Rect::from_center_size(
            Pos2::new(rect.right() - TMUXX_TAG_WIDTH / 2.0 - 4.0, rect.center().y),
            Vec2::new(TMUXX_TAG_WIDTH, 18.0),
        );
        paint_tmuxx_tag(ui.painter(), tag, foreground, "tmuxx");
        label_rect.max.x = tag.left() - 6.0;
    }
    if pinned {
        paint_pin(
            ui.painter(),
            Rect::from_center_size(
                Pos2::new(label_rect.right() - 11.0, rect.center().y),
                Vec2::splat(14.0),
            ),
            foreground,
        );
        label_rect.max.x -= 20.0;
    }
    label_rect.min.x = text_left.min(label_rect.right());
    let label_rect = paint_working(
        ui.painter(),
        label_rect,
        row.working,
        if row.focused {
            foreground
        } else {
            ui.visuals().weak_text_color()
        },
    );
    if !matches!(row.target, Target::Quad { .. }) || !expansion.is_open(row.target) {
        paint_label(
            ui,
            (&row.label, &row.metadata_icons),
            label_rect,
            label_rect
                .with_min_x(text_left)
                .with_max_x(label_rect.right() - CRUMB_PADDING),
            foreground,
            &[],
            Some((
                bold_font,
                LabelBackground {
                    fill: ui.visuals().panel_fill.blend(fill),
                    accent: accent_color,
                },
            )),
        );
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(
            egui::WidgetType::SelectableLabel,
            ui.is_enabled(),
            row.focused,
            if pinned {
                format!("{} · Pinned", description(row))
            } else {
                description(row)
            },
        )
    });
    response
}

fn search_results(
    ui: &mut egui::Ui,
    (rows, visible): (&[Row], &[usize]),
    expansion: &mut Expansion,
    matches: &HashMap<Target, &crate::outliner::SearchResult>,
    (selected_pane, changed): (Option<Id>, bool),
    platform_accent: [u8; 3],
    statuses: &HashMap<Target, Vec<&Row>>,
) -> Output {
    let scroll = egui::ScrollArea::vertical()
        .id_salt("outliner-search-results")
        .max_height(
            ui.available_rect_before_wrap()
                .intersect(ui.clip_rect())
                .height(),
        )
        .min_scrolled_height(0.0)
        .auto_shrink([false, false])
        .animated(false);
    let mut output = Output::default();
    let bold_font = bold_label_font(ui, 13.0);
    let no_statuses = HashMap::new();
    scroll.show(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 2.0;
        if rows.is_empty() {
            ui.weak("No matching panels");
        }
        for &index in visible {
            let row = &rows[index];
            let accent = TabAccent::new(row.color, platform_accent);
            let Some(result) = matches.get(&row.target) else {
                let response =
                    paint_tree_row(ui, rows, index, expansion, false, accent, &bold_font);
                if response.clicked() {
                    response.surrender_focus();
                    output.selected = Some(row.target);
                }
                if response.hovered() {
                    output.hovered = Some(row.target);
                }
                row_tooltip(response, row, "", row.tmuxx.as_deref());
                continue;
            };
            let Target::Pane { pane, .. } = row.target else {
                continue;
            };
            let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW_HEIGHT));
            let response = ui.interact(
                rect,
                egui::Id::new(("outliner-search-result", pane)),
                Sense::click(),
            );
            let active = selected_pane == Some(pane);
            let color = if row.focused {
                rgb(accent.foreground)
            } else {
                ui.visuals().text_color()
            };
            let fill = if row.focused {
                Color32::TRANSPARENT
            } else if active {
                color.gamma_multiply(0.12)
            } else if response.hovered() || response.has_focus() {
                ui.visuals().widgets.hovered.bg_fill
            } else {
                Color32::TRANSPARENT
            };
            ui.painter().rect_filled(rect, 3, fill);
            let breadcrumb = &result.path[row.depth..];
            let breadcrumb = match breadcrumb.first().map(|row| row.target) {
                Some(Target::Window(_)) => &breadcrumb[1..],
                _ => breadcrumb,
            };
            let quad_highlight = paint_compact_focus(ui.painter(), rect, breadcrumb, accent);
            if active {
                ui.painter().rect_stroke(
                    rect.shrink(0.5),
                    3,
                    Stroke::new(1.0, color),
                    egui::StrokeKind::Inside,
                );
            }
            let mut label_rect = paint_working(
                ui.painter(),
                rect,
                row.working,
                if row.focused {
                    color
                } else {
                    ui.visuals().weak_text_color()
                },
            );
            if row.depth > 0 {
                let indent = (row.depth + 1) as f32 * INDENT;
                label_rect.min.x += indent.min((label_rect.width() - 100.0).max(0.0));
            }
            let mut child = ui.new_child(
                egui::UiBuilder::new()
                    .id_salt(("search-path", pane))
                    .max_rect(label_rect.shrink2(Vec2::new(3.0, 2.0))),
            );
            let interaction = compact_path(
                &mut child,
                breadcrumb,
                // Only omit sibling buttons when the parent has its own tree row.
                if row.depth > 0 && breadcrumb.len() == 1 {
                    &no_statuses
                } else {
                    statuses
                },
                Some(&result.highlights),
                quad_highlight,
                Some((accent, ui.visuals().panel_fill.blend(fill))),
            );
            if active && changed {
                response.scroll_to_me(None);
            }
            response.widget_info(|| {
                egui::WidgetInfo::selected(
                    egui::WidgetType::SelectableLabel,
                    true,
                    active,
                    if row.working > 0 {
                        format!("Search result: {} · {} running", row.label, row.working)
                    } else {
                        format!("Search result: {}", row.label)
                    },
                )
            });
            if let Some(selected) = interaction.selected {
                output.selected = Some(selected);
            } else if response.clicked() {
                response.surrender_focus();
                output.selected = Some(row.target);
            }
            if let Some(hovered) = interaction
                .hovered
                .or(response.hovered().then_some(row.target))
            {
                output.hovered = Some(hovered);
            }
            if response.hovered() || response.is_tooltip_open() {
                row_tooltip(response, row, "", row.tmuxx.as_deref());
            }
        }
    });
    output
}

fn focused_panel(
    ui: &mut egui::Ui,
    rows: &[Row],
    pins: &[Vec<Row>],
    platform_accent: [u8; 3],
    statuses: &HashMap<Target, Vec<&Row>>,
) -> Output {
    if pins
        .iter()
        .any(|path| path.last().is_some_and(|row| row.focused) || focused_quad(path).is_some())
    {
        return Output::default();
    }
    let Some(pane) = rows.iter().find_map(|row| match row.target {
        Target::Pane { pane, .. } if row.focused => Some(pane),
        _ => None,
    }) else {
        return Output::default();
    };
    let Some(path) = pinned_paths(rows, &[pane]).pop() else {
        return Output::default();
    };
    let path = match path.first().map(|row| row.target) {
        Some(Target::Window(_)) => &path[1..],
        _ => path.as_slice(),
    };
    let row = path.last().unwrap();
    let accent = TabAccent::new(row.color, platform_accent);
    let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW_HEIGHT));
    let quad_highlight = paint_compact_focus(ui.painter(), rect, path, accent);
    let rect = paint_working(ui.painter(), rect, row.working, rgb(accent.foreground));
    let fill = ui.visuals().panel_fill;
    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .id_salt(("focused-path", pane))
            .max_rect(rect.shrink2(Vec2::new(3.0, 2.0))),
    );
    compact_path(
        &mut child,
        path,
        statuses,
        None,
        quad_highlight,
        Some((accent, fill)),
    )
}

fn pins(
    ui: &mut egui::Ui,
    paths: &[Vec<Row>],
    pinned_panes: &[Id],
    platform_accent: [u8; 3],
    statuses: &HashMap<Target, Vec<&Row>>,
) -> Output {
    let mut output = Output::default();
    if paths.is_empty() {
        return output;
    }
    let panes: Vec<_> = paths
        .iter()
        .filter_map(|path| match path.last()?.target {
            Target::Pane { pane, .. } => Some(pane),
            _ => None,
        })
        .collect();
    egui::ScrollArea::vertical()
        .id_salt("outliner-pins")
        .max_height(
            (ui.available_rect_before_wrap()
                .intersect(ui.clip_rect())
                .height()
                * 0.35)
                .clamp(ROW_HEIGHT, 180.0),
        )
        .min_scrolled_height(ROW_HEIGHT)
        .auto_shrink([false, true])
        .animated(false)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            let number_width = ui
                .painter()
                .layout_no_wrap(
                    pinned_panes.len().to_string(),
                    FontId::monospace(11.0),
                    ui.visuals().weak_text_color(),
                )
                .size()
                .x
                + 6.0;
            let mut pin_numbers = pinned_panes.iter().enumerate();
            for (index, (&pane, path)) in panes.iter().zip(paths).enumerate() {
                let (number, _) = pin_numbers
                    .find(|(_, id)| **id == pane)
                    .expect("pinned paths follow pin order");
                let path = match path.first().map(|row| row.target) {
                    Some(Target::Window(_)) => &path[1..],
                    _ => path.as_slice(),
                };
                let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), ROW_HEIGHT));
                let row = path.last().unwrap();
                let accent = TabAccent::new(row.color, platform_accent);
                let quad_highlight = paint_compact_focus(ui.painter(), rect, path, accent);
                let highlighted = row.focused || quad_highlight.is_some();
                let foreground = if highlighted {
                    rgb(accent.foreground)
                } else {
                    ui.visuals().text_color()
                };
                let weak_foreground = if highlighted {
                    foreground
                } else {
                    ui.visuals().weak_text_color()
                };
                let number_rect =
                    Rect::from_min_size(rect.min, Vec2::new(number_width, ROW_HEIGHT));
                let number_handle = ui.interact(
                    number_rect,
                    egui::Id::new(("outliner-pin-number", pane)),
                    Sense::drag(),
                );
                number_handle.dnd_set_drag_payload(pane);
                if number_handle.dragged() {
                    ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                }
                if number_handle.hovered() || number_handle.has_focus() || number_handle.dragged() {
                    ui.painter().rect_stroke(
                        number_rect.shrink(2.0),
                        3,
                        Stroke::new(1.0, weak_foreground),
                        egui::StrokeKind::Inside,
                    );
                }
                ui.painter().text(
                    Pos2::new(rect.left() + number_width - 6.0, rect.center().y),
                    egui::Align2::RIGHT_CENTER,
                    (number + 1).to_string(),
                    FontId::monospace(11.0),
                    weak_foreground,
                );
                let handle_rect = Rect::from_min_size(
                    rect.min + Vec2::new(number_width, 0.0),
                    Vec2::new(22.0, ROW_HEIGHT),
                );
                let handle = ui.interact(
                    handle_rect,
                    egui::Id::new(("outliner-pin", pane)),
                    Sense::click(),
                );
                if handle.hovered() || handle.has_focus() {
                    ui.painter().rect_stroke(
                        handle_rect.shrink(2.0),
                        3,
                        Stroke::new(1.0, weak_foreground),
                        egui::StrokeKind::Inside,
                    );
                }
                paint_pin(
                    ui.painter(),
                    Rect::from_center_size(handle_rect.center(), Vec2::splat(16.0)),
                    foreground,
                );
                let label = format!("Unpin panel: {}", path.last().unwrap().label);
                handle.widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Button, ui.is_enabled(), &label)
                });
                ui.ctx().accesskit_node_builder(handle.id, |node| {
                    node.set_description(format!("Pin {}", number + 1));
                });
                if handle.clicked() {
                    handle.surrender_focus();
                    output.unpin = Some(pane);
                }
                handle
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(label);
                number_handle.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        ui.is_enabled(),
                        format!("Reorder pinned panel: {}", path.last().unwrap().label),
                    )
                });
                ui.ctx().accesskit_node_builder(number_handle.id, |node| {
                    node.set_description(format!("Pin {}", number + 1));
                    if index > 0 {
                        node.add_action(egui::accesskit::Action::Decrement);
                    }
                    if index + 1 < panes.len() {
                        node.add_action(egui::accesskit::Action::Increment);
                    }
                });
                let has_focus = number_handle.has_focus();
                let (up, down) = ui.input_mut(|input| {
                    (
                        input.has_accesskit_action_request(
                            number_handle.id,
                            egui::accesskit::Action::Decrement,
                        ) || has_focus
                            && input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowUp),
                        input.has_accesskit_action_request(
                            number_handle.id,
                            egui::accesskit::Action::Increment,
                        ) || has_focus
                            && input.consume_key(egui::Modifiers::ALT, egui::Key::ArrowDown),
                    )
                });
                if up && index > 0 {
                    output.reorder = Some((pane, Some(panes[index - 1])));
                } else if down && index + 1 < panes.len() {
                    output.reorder = Some((pane, panes.get(index + 2).copied()));
                }
                number_handle.on_hover_text("Drag to reorder · Alt+↑/↓ to move");

                let crumb_rect = Rect::from_min_max(
                    Pos2::new(handle_rect.right() + 3.0, rect.top() + 2.0),
                    rect.max,
                );
                let crumb_rect = paint_working(
                    ui.painter(),
                    crumb_rect,
                    row.working,
                    if row.focused {
                        foreground
                    } else {
                        ui.visuals().weak_text_color()
                    },
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(("pinned-path", pane))
                        .max_rect(crumb_rect),
                );
                let interaction = compact_path(
                    &mut child,
                    path,
                    statuses,
                    None,
                    quad_highlight,
                    Some((accent, ui.visuals().panel_fill)),
                );
                output.selected = interaction.selected.or(output.selected);
                output.hovered = interaction.hovered.or(output.hovered);
                let blank =
                    Rect::from_min_max(Pos2::new(child.min_rect().right(), rect.top()), rect.max);
                if blank.width() > 0.0 {
                    let response =
                        ui.interact(blank, ui.id().with(("pin-tail", pane)), Sense::click());
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            ui.is_enabled(),
                            format!("Pinned panel: {}", path.last().unwrap().label),
                        )
                    });
                    if response.clicked() {
                        output.selected = path.last().map(|row| row.target);
                    }
                    if response.hovered() {
                        output.hovered = path.last().map(|row| row.target);
                    }
                }
                let drop = ui.interact(
                    rect,
                    egui::Id::new(("outliner-pin-drop", pane)),
                    Sense::hover(),
                );
                if let Some(dragged) = drop.dnd_hover_payload::<Id>()
                    && *dragged != pane
                {
                    let after = ui.input(|input| {
                        input
                            .pointer
                            .interact_pos()
                            .is_some_and(|point| point.y > rect.center().y)
                    });
                    let before = if after {
                        panes.get(index + 1).copied()
                    } else {
                        Some(pane)
                    };
                    ui.painter().hline(
                        rect.x_range(),
                        if after { rect.bottom() } else { rect.top() },
                        Stroke::new(2.0, ui.visuals().text_color()),
                    );
                    if let Some(dragged) = drop.dnd_release_payload::<Id>() {
                        output.reorder = Some((*dragged, before));
                    }
                }
            }
        });
    ui.separator();
    output
}

/// A neutral pushpin shared by the outliner and terminal directory badges.
pub fn paint_pin(painter: &egui::Painter, rect: Rect, color: Color32) {
    let point = |x: f32, y: f32| rect.min + Vec2::new(x * rect.width(), y * rect.height());
    painter.line_segment(
        [point(0.5, 0.55), point(0.5, 0.95)],
        Stroke::new(1.2, color),
    );
    painter.rect_filled(
        Rect::from_min_max(point(0.3, 0.1), point(0.7, 0.25)),
        0,
        color,
    );
    painter.rect_filled(
        Rect::from_min_max(point(0.4, 0.25), point(0.6, 0.45)),
        0,
        color,
    );
    painter.add(egui::Shape::convex_polygon(
        vec![
            point(0.4, 0.4),
            point(0.6, 0.4),
            point(0.78, 0.6),
            point(0.22, 0.6),
        ],
        color,
        Stroke::NONE,
    ));
}

/// Draw the window header breadcrumb; width is bounded even for long pane labels.
pub fn breadcrumb(ui: &mut egui::Ui, rows: &[Row], max_width: f32) -> Option<Target> {
    let path: Vec<_> = rows
        .iter()
        .filter(|row| row.focused || row.ancestor)
        .cloned()
        .collect();
    ui.scope(|ui| {
        ui.set_max_width(max_width.min(ui.available_width()));
        let accent = ui.visuals().selection.bg_fill;
        let background = ui.painter().add(egui::Shape::Noop);
        let selected = compact_path(ui, &path, &panel_status_groups(rows), None, None, None);
        ui.painter().set(
            background,
            egui::Shape::rect_filled(ui.min_rect(), 4, accent.gamma_multiply(0.15)),
        );
        selected.selected
    })
    .inner
}

pub fn panel_breadcrumb(
    ui: &mut egui::Ui,
    result: &SearchResult,
    selected: bool,
    mut background: LabelBackground,
) -> egui::Response {
    let (panel, parents) = result.path.split_last().unwrap();
    let (_, rect) = ui.allocate_space(Vec2::new(ui.available_width(), 32.0));
    let response = ui.interact(rect, ui.id().with(panel.target), Sense::click());
    if ui.is_rect_visible(rect) {
        let visuals = ui.style().interact_selectable(&response, selected);
        ui.painter().rect_filled(rect, 5, visuals.weak_bg_fill);
        if response.has_focus() {
            ui.painter()
                .rect_stroke(rect, 5, visuals.fg_stroke, egui::StrokeKind::Inside);
        }
        background.fill = background.fill.blend(visuals.weak_bg_fill);
        background.accent = panel.color.map_or(background.accent, rgb);
        let bounds = rect.shrink2(Vec2::new(4.0, (rect.height() - CRUMB_HEIGHT) / 2.0));
        let mut path_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bounds)
                .layout(egui::Layout::top_down(egui::Align::Min)),
        );
        path_ui.set_clip_rect(rect.intersect(ui.clip_rect()));
        breadcrumb_path(
            &mut path_ui,
            &result.path,
            bounds.width(),
            BreadcrumbMode::Display(&result.highlights),
            None,
            Some(background),
            CRUMB_PADDING,
        );
    }
    let panel = description(panel);
    let label = parents
        .iter()
        .filter(|row| !matches!(row.target, Target::Quad { .. }))
        .map(|row| row.label.as_str())
        .chain([panel.as_str()])
        .collect::<Vec<_>>()
        .join(" › ");
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, &label)
    });
    response.on_hover_text(label)
}

enum BreadcrumbMode<'a> {
    Navigate,
    Search(&'a [Range<usize>]),
    Display(&'a [Range<usize>]),
}

fn breadcrumb_path(
    ui: &mut egui::Ui,
    rows: &[Row],
    max_width: f32,
    mode: BreadcrumbMode<'_>,
    quad_highlight: Option<QuadHighlight>,
    label_background: Option<LabelBackground>,
    trailing_padding: f32,
) -> Output {
    if rows.is_empty() || max_width <= 0.0 {
        return Output::default();
    }
    let (highlights, sense) = match mode {
        BreadcrumbMode::Navigate => (&[][..], Some(Sense::click())),
        BreadcrumbMode::Search(highlights) => (highlights, Some(Sense::hover())),
        BreadcrumbMode::Display(highlights) => (highlights, None),
    };
    let bold_font = label_background.map(|_| bold_label_font(ui, 13.0));
    let suffix = bold_font.as_ref().zip(label_background);
    let label_color = label_background
        .is_none()
        .then(|| ui.visuals().selection.bg_fill);
    let foreground = ui.visuals().text_color();
    let right_padding = |index| {
        if index + 1 == rows.len() {
            trailing_padding
        } else {
            CRUMB_PADDING
        }
    };
    let labels: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(index, row)| {
            let repeated = |label: &str| {
                rows[index + 1..]
                    .iter()
                    .any(|next| !matches!(next.target, Target::Quad { .. }) && next.label == label)
            };
            let label = if matches!(row.target, Target::Quad { .. })
                || row.tab_index.is_none() && repeated(&row.label)
            {
                ""
            } else if matches!(row.target, Target::Window(_)) {
                row.label
                    .split_once(" · ")
                    .filter(|(_, suffix)| repeated(suffix))
                    .map_or(row.label.as_str(), |(window, _)| window)
            } else {
                &row.label
            };
            label.to_owned()
        })
        .collect();
    let mut widths: Vec<f32> = rows
        .iter()
        .zip(&labels)
        .enumerate()
        .map(|(index, (row, label))| {
            let icons = icons::Icons::layout(ui, &row.metadata_icons, max_width);
            let icon_gap = if icons.width > 0.0 && !label.is_empty() {
                CRUMB_ICON_GAP
            } else {
                0.0
            };
            let job = label_job(
                label,
                FontId::proportional(13.0),
                foreground,
                &[],
                suffix.map(|(font, background)| (font, Some(background))),
            );
            ui.painter().layout_job(job).size().x
                + icons.width
                + icon_gap
                + CRUMB_PADDING
                + right_padding(index)
                + if row.tab_index.is_none() {
                    row_icon_width(row)
                        + if label.is_empty() {
                            0.0
                        } else {
                            CRUMB_ICON_GAP
                        }
                } else {
                    0.0
                }
        })
        .collect();
    let separator = 12.0;
    let width = (widths.iter().sum::<f32>() + separator * (rows.len() - 1) as f32)
        .min(max_width)
        .min(ui.available_width());
    let (_, bounds) = ui.allocate_space(Vec2::new(width, CRUMB_HEIGHT));
    let separator = separator.min(width / rows.len() as f32);
    let available = (width - separator * (rows.len() - 1) as f32).max(0.0);
    // Give short names their space before sharing the rest among truncated names.
    let mut order: Vec<_> = (0..rows.len()).collect();
    order.sort_by(|&a, &b| widths[a].total_cmp(&widths[b]));
    let mut remaining = available;
    for (slot, index) in order.into_iter().enumerate() {
        widths[index] = widths[index].min(remaining / (rows.len() - slot) as f32);
        remaining -= widths[index];
    }
    let mut x = bounds.left();
    let mut output = Output::default();
    for (index, row) in rows.iter().enumerate() {
        let highlight = quad_highlight.filter(|highlight| index <= highlight.index);
        let foreground = highlight.map_or(foreground, |highlight| rgb(highlight.accent.foreground));
        let weak_foreground = highlight.map_or(ui.visuals().weak_text_color(), |highlight| {
            rgb(highlight.accent.foreground)
        });
        if index > 0 {
            ui.painter()
                .with_clip_rect(bounds.intersect(ui.clip_rect()))
                .text(
                    Pos2::new(x + separator / 2.0, bounds.center().y),
                    egui::Align2::CENTER_CENTER,
                    "›",
                    FontId::proportional(16.0),
                    weak_foreground,
                );
            x += separator;
        }
        let width = widths[index];
        let rect = Rect::from_min_size(
            Pos2::new(x, bounds.top()),
            Vec2::new(width, bounds.height()),
        );
        if let Some(highlight) = highlight
            && index == highlight.index
        {
            let mut highlight_rect = highlight.rect;
            highlight_rect.max.x = rect.right();
            ui.painter().set(
                highlight.shape,
                egui::Shape::rect_filled(highlight_rect, 4, rgb(highlight.accent.background)),
            );
        }
        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let text_left = if row.tab_index.is_some() {
            x + CRUMB_PADDING
        } else {
            let icons = Rect::from_min_max(Pos2::new(x + CRUMB_PADDING, rect.top()), rect.max);
            paint_row_icons(&painter, icons, row, foreground);
            x + CRUMB_PADDING + row_icon_width(row) + CRUMB_ICON_GAP
        };
        paint_label(
            ui,
            (&labels[index], &row.metadata_icons),
            rect,
            rect.with_min_x(text_left)
                .with_max_x(rect.right() - right_padding(index)),
            label_color.unwrap_or(foreground),
            if index + 1 == rows.len() {
                highlights
            } else {
                &[]
            },
            suffix.map(|(font, mut background)| {
                if let Some(highlight) = highlight {
                    background.fill = rgb(highlight.accent.background);
                }
                (font, background)
            }),
        );
        if let Some(sense) = sense {
            let response = ui.interact(rect, ui.id().with(("breadcrumb", row.target)), sense);
            if response.hovered() {
                output.hovered = Some(row.target);
            }
            if response.hovered() || response.has_focus() {
                painter.rect_stroke(
                    rect.shrink(0.5),
                    3,
                    Stroke::new(1.0, weak_foreground),
                    egui::StrokeKind::Inside,
                );
            }
            response.widget_info(|| {
                egui::WidgetInfo::labeled(
                    if sense.senses_click() {
                        egui::WidgetType::Button
                    } else {
                        egui::WidgetType::Label
                    },
                    ui.is_enabled(),
                    description(row),
                )
            });
            if response.clicked() {
                response.surrender_focus();
                output.selected = Some(row.target);
            }
            row_tooltip(response, row, "", None);
        }
        x += width;
    }
    output
}

fn panel_status_groups(rows: &[Row]) -> HashMap<Target, Vec<&Row>> {
    let mut groups = HashMap::<_, Vec<_>>::new();
    let mut quads = Vec::<&Row>::new();
    for row in rows {
        while quads.last().is_some_and(|quad| quad.depth >= row.depth) {
            quads.pop();
        }
        match row.target {
            Target::Quad { .. } => quads.push(row),
            Target::Pane { tab, .. }
                if row.agent_state.is_some() || !row.metadata_icons.is_empty() =>
            {
                let parent = quads.last().map_or(Target::Tab(tab), |quad| quad.target);
                groups.entry(parent).or_default().push(row);
            }
            _ => {}
        }
    }
    groups
}

#[derive(Clone, Copy)]
struct QuadHighlight {
    index: usize,
    rect: Rect,
    accent: TabAccent,
    shape: egui::layers::ShapeIdx,
}

fn focused_quad(path: &[Row]) -> Option<usize> {
    path.iter()
        .position(|row| row.ancestor && matches!(row.target, Target::Quad { .. }))
}

fn paint_compact_focus(
    painter: &egui::Painter,
    rect: Rect,
    path: &[Row],
    accent: TabAccent,
) -> Option<QuadHighlight> {
    if path.last()?.focused {
        painter.rect_filled(rect, 4, rgb(accent.background));
        return None;
    }
    let index = focused_quad(path)?;
    // Insert the fill behind the controls before breadcrumb layout sets its right edge.
    let shape = painter.add(egui::Shape::Noop);
    Some(QuadHighlight {
        index,
        rect,
        accent,
        shape,
    })
}

fn compact_path(
    ui: &mut egui::Ui,
    path: &[Row],
    statuses: &HashMap<Target, Vec<&Row>>,
    highlights: Option<&[Range<usize>]>,
    quad_highlight: Option<QuadHighlight>,
    style: Option<(TabAccent, Color32)>,
) -> Output {
    let [parents @ .., row] = path else {
        return Output::default();
    };
    let label_background = style.map(|(accent, fill)| {
        let accent_fill = rgb(accent.background);
        if row.focused {
            let foreground = rgb(accent.foreground);
            ui.visuals_mut().override_text_color = Some(foreground);
            ui.visuals_mut().weak_text_color = Some(foreground);
        }
        LabelBackground {
            fill: if row.focused { accent_fill } else { fill },
            accent: accent_fill,
        }
    });
    let parent = match (row.target, parents.last().map(|row| row.target)) {
        (Target::Pane { .. }, Some(quad @ Target::Quad { .. })) => Some(quad),
        (Target::Pane { tab, .. }, _) => Some(Target::Tab(tab)),
        _ => None,
    };
    let max_width = ui.available_width();
    // shortcut: sibling icons get at most half the row, revisit if large groups need overflow navigation.
    let padding = 2.0 * SIBLING_ICON_PADDING;
    let budget = max_width / 2.0 - padding;
    let mut remaining = budget;
    let mut buttons = Vec::new();
    for sibling in parent
        .and_then(|parent| statuses.get(&parent))
        .into_iter()
        .flatten()
    {
        if remaining <= padding {
            break;
        }
        if sibling.target == row.target {
            continue;
        }
        let agent_width = if sibling.agent_state.is_some() {
            AGENT_ICON_SIZE
        } else {
            0.0
        };
        let gap = if agent_width > 0.0 {
            CRUMB_ICON_GAP
        } else {
            0.0
        };
        let icons = icons::Icons::layout(
            ui,
            &sibling.metadata_icons,
            remaining - padding - agent_width - gap,
        );
        let content = agent_width
            + if icons.width > 0.0 {
                gap + icons.width
            } else {
                0.0
            };
        let width = content + padding;
        if content > 0.0 && width <= remaining {
            buttons.push((sibling, icons, agent_width + gap, width));
            remaining -= width;
        }
    }
    let trailing_padding = if buttons.is_empty() {
        CRUMB_PADDING
    } else {
        SIBLING_ICON_PADDING
    };
    let mut output = breadcrumb_path(
        ui,
        path,
        max_width - (budget - remaining),
        highlights.map_or(BreadcrumbMode::Navigate, BreadcrumbMode::Search),
        quad_highlight,
        label_background,
        trailing_padding,
    );
    if highlights.is_some() && output.hovered.is_some() {
        output.hovered = Some(row.target);
    }
    let mut left = ui.min_rect().right();
    let top = ui.min_rect().top();
    let foreground = ui.visuals().text_color();
    for (sibling, icons, metadata_offset, width) in buttons {
        let rect = Rect::from_min_size(Pos2::new(left, top), Vec2::new(width, CRUMB_HEIGHT));
        ui.expand_to_include_rect(rect);
        let response = ui.interact(
            rect,
            ui.id().with(("sibling-status", sibling.target)),
            Sense::click(),
        );
        if response.hovered() || response.has_focus() {
            ui.painter().rect_stroke(
                rect.shrink(0.5),
                3,
                Stroke::new(1.0, foreground),
                egui::StrokeKind::Inside,
            );
        }
        let icon_left = left + SIBLING_ICON_PADDING;
        if let Some(state) = sibling.agent_state {
            crate::deck::paint_state(
                ui.painter(),
                Rect::from_center_size(
                    Pos2::new(icon_left + AGENT_ICON_SIZE / 2.0, rect.center().y),
                    Vec2::splat(AGENT_ICON_SIZE),
                ),
                state,
            );
        }
        icons.paint(
            ui.painter(),
            icon_left + metadata_offset,
            rect.center().y,
            foreground,
        );
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!("Focus sibling {}", description(sibling)),
            )
        });
        if response.clicked() {
            response.surrender_focus();
            output.selected = Some(sibling.target);
        }
        if response.hovered() {
            output.hovered = Some(sibling.target);
        }
        row_tooltip(
            response.on_hover_cursor(egui::CursorIcon::PointingHand),
            sibling,
            "",
            None,
        );
        left = rect.right();
    }
    output
}

fn row_icon_width(row: &Row) -> f32 {
    ICON_SIZE
        + if row.agent_state.is_some() {
            CRUMB_ICON_GAP + AGENT_ICON_SIZE
        } else {
            0.0
        }
}

fn paint_row_icons(painter: &egui::Painter, rect: Rect, row: &Row, foreground: Color32) {
    let scale = (rect.width() / row_icon_width(row)).clamp(0.0, 1.0);
    paint_icon(
        painter,
        Rect::from_center_size(
            Pos2::new(rect.left() + ICON_SIZE * scale / 2.0, rect.center().y),
            Vec2::splat(ICON_SIZE * scale),
        ),
        row,
        foreground,
    );
    if let Some(state) = row.agent_state {
        crate::deck::paint_state(
            painter,
            Rect::from_center_size(
                Pos2::new(
                    rect.left() + (ICON_SIZE + CRUMB_ICON_GAP + AGENT_ICON_SIZE / 2.0) * scale,
                    rect.center().y,
                ),
                Vec2::splat(AGENT_ICON_SIZE * scale),
            ),
            state,
        );
    }
}

pub fn bold_label_font(_ui: &egui::Ui, size: f32) -> FontId {
    #[cfg(target_os = "windows")]
    {
        let family = egui::FontFamily::Name(BOLD_UI_FONT.into());
        if _ui.fonts(|fonts| fonts.definitions().families.contains_key(&family)) {
            return FontId::new(size, family);
        }
    }
    FontId::proportional(size)
}

#[derive(Clone, Copy)]
pub struct LabelBackground {
    pub fill: Color32,
    pub accent: Color32,
}

impl LabelBackground {
    fn suffix_color(self, search_fill: Color32) -> Color32 {
        const MIN_CONTRAST: f32 = 4.5;
        let background = self.fill.blend(search_fill);
        if contrast(self.accent, background) >= MIN_CONTRAST {
            return self.accent;
        }
        let endpoint = if contrast(Color32::BLACK, background) >= contrast(Color32::WHITE, background)
        {
            Color32::BLACK
        } else {
            Color32::WHITE
        };
        let (mut low, mut high) = (0.0, 1.0);
        let mut text = endpoint;
        // Eight steps are enough to resolve an 8-bit shade adjustment.
        for _ in 0..8 {
            let mix = (low + high) / 2.0;
            let candidate = self.accent.lerp_to_gamma(endpoint, mix);
            if contrast(candidate, background) >= MIN_CONTRAST {
                high = mix;
                text = candidate;
            } else {
                low = mix;
            }
        }
        text
    }
}

fn contrast(foreground: Color32, background: Color32) -> f32 {
    let luminance = |color| {
        let [r, g, b, _] = egui::Rgba::from(color).to_array();
        0.2126 * r + 0.7152 * g + 0.0722 * b
    };
    let a = luminance(foreground);
    let b = luminance(background);
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

pub fn label_job(
    label: &str,
    font: FontId,
    foreground: Color32,
    highlights: &[Range<usize>],
    suffix: Option<(&FontId, Option<LabelBackground>)>,
) -> egui::text::LayoutJob {
    let mut suffixes = Vec::new();
    if suffix.is_some() {
        let mut offset = 0;
        for item in label.split_inclusive(',') {
            let name = item.trim_end_matches(',').trim_end();
            if let Some((prefix, suffix)) = name.rsplit_once('.')
                && !prefix.trim().is_empty()
                && !suffix.is_empty()
            {
                suffixes.push(offset + prefix.len() + 1..offset + name.len());
            }
            offset += item.len();
        }
    }

    let mut job = egui::text::LayoutJob::simple_singleline(label.to_owned(), font, foreground);
    if suffixes.is_empty() && highlights.is_empty() {
        return job;
    }
    let mut boundaries = vec![0, label.len()];
    boundaries.extend(
        suffixes
            .iter()
            .chain(highlights)
            .flat_map(|range| [range.start, range.end]),
    );
    boundaries.sort_unstable();
    boundaries.dedup();
    let base = job.sections[0].format.clone();
    job.sections = boundaries
        .windows(2)
        .map(|bounds| {
            let start = bounds[0];
            let contains = |ranges: &[Range<usize>]| {
                ranges
                    .get(ranges.partition_point(|range| range.end <= start))
                    .is_some_and(|range| range.contains(&start))
            };
            let mut format = base.clone();
            let matched = contains(highlights);
            if matched {
                format.background = foreground.gamma_multiply(0.15);
            }
            if let Some((font, background)) = suffix
                && contains(&suffixes)
            {
                format.font_id = font.clone();
                format.coords.push("wght", 700.0);
                if let Some(background) = background {
                    format.color = background.suffix_color(format.background);
                }
            }
            if matched {
                format.underline = Stroke::new(1.0, format.color);
            }
            egui::text::LayoutSection {
                leading_space: 0.0,
                byte_range: egui::text::ByteIndex(start)..egui::text::ByteIndex(bounds[1]),
                format,
            }
        })
        .collect();
    job
}

fn paint_label(
    ui: &egui::Ui,
    (label, icons): (&str, &str),
    clip: Rect,
    rect: Rect,
    foreground: Color32,
    highlights: &[Range<usize>],
    suffix: Option<(&FontId, LabelBackground)>,
) {
    let width = rect.width();
    if width <= 0.0 {
        return;
    }
    let left = rect.left();
    let painter = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
    let gap = if label.is_empty() {
        0.0
    } else {
        CRUMB_ICON_GAP
    };
    let font = FontId::proportional(13.0);
    let label_start = label
        .chars()
        .next()
        .filter(|_| !icons.is_empty())
        .map_or(0.0, |ch| painter.fonts_mut(|fonts| fonts.glyph_width(&font, ch)));
    let icons = icons::Icons::layout(ui, icons, width - gap - label_start);
    let mut job = label_job(
        label,
        font,
        foreground,
        highlights,
        suffix.map(|(font, background)| (font, Some(background))),
    );
    let label_width = if icons.width > 0.0 {
        width - icons.width - gap
    } else {
        width
    };
    job.wrap.max_width = label_width;
    job.wrap.max_rows = 1;
    let galley = painter.layout_job(job);
    let icon_left = left + galley.size().x.min(label_width) + gap;
    painter.galley(
        Pos2::new(left, rect.center().y - galley.size().y / 2.0),
        galley,
        foreground,
    );
    icons.paint(&painter, icon_left, rect.center().y, foreground);
}

pub fn paint_quad_root(painter: &egui::Painter, rect: Rect, color: Color32) {
    if !rect.is_positive() {
        return;
    }
    let inset = 2.5_f32.min(rect.width() / 4.0).min(rect.height() / 4.0);
    for bounds in [rect, rect.shrink(inset)] {
        painter.rect_stroke(bounds, 1, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    }
}

fn paint_icon(painter: &egui::Painter, rect: Rect, row: &Row, color: Color32) {
    if matches!(row.target, Target::Window(_)) {
        let bounds = rect.shrink2(Vec2::new(1.5, 3.0));
        painter.rect_stroke(bounds, 1, Stroke::new(1.0, color), egui::StrokeKind::Inside);
        painter.rect_filled(
            Rect::from_min_size(bounds.min, Vec2::new(bounds.width(), 4.0)),
            1,
            color,
        );
        return;
    }
    let zoomed = row.zoom != Zoom::None;
    let outer = rect.shrink(3.0);
    let quad = matches!(row.target, Target::Quad { .. });
    if row.explicit_quad_root {
        paint_quad_root(painter, rect.shrink(0.5), color);
    } else {
        painter.rect_stroke(outer, 1, Stroke::new(1.0, color), egui::StrokeKind::Inside);
    }
    let inner = outer.shrink(1.5);
    let position = Rect::from_min_size(
        inner.min + Vec2::new(row.rect.x * inner.width(), row.rect.y * inner.height()),
        Vec2::new(
            row.rect.width * inner.width(),
            row.rect.height * inner.height(),
        ),
    );
    if quad {
        painter.rect_stroke(
            position,
            0,
            Stroke::new(1.0, color),
            egui::StrokeKind::Inside,
        );
    } else {
        painter.rect_filled(position, 0, color);
    }
    if zoomed {
        // Corner brackets mark zoom without hiding the pane's original position.
        for (corner, direction) in [
            (rect.left_top(), Vec2::new(1.0, 1.0)),
            (rect.right_top(), Vec2::new(-1.0, 1.0)),
            (rect.left_bottom(), Vec2::new(1.0, -1.0)),
            (rect.right_bottom(), Vec2::new(-1.0, -1.0)),
        ] {
            painter.line_segment(
                [corner, corner + Vec2::new(direction.x * 4.0, 0.0)],
                Stroke::new(1.5, color),
            );
            painter.line_segment(
                [corner, corner + Vec2::new(0.0, direction.y * 4.0)],
                Stroke::new(1.5, color),
            );
        }
    }
}

fn paint_working(painter: &egui::Painter, mut rect: Rect, working: usize, color: Color32) -> Rect {
    if working == 0 {
        return rect;
    }
    let galley = painter.layout_no_wrap(format!("▶ {working}"), FontId::proportional(13.0), color);
    let left = (rect.right() - 6.0 - galley.size().x).max(rect.left());
    painter
        .with_clip_rect(rect.intersect(painter.clip_rect()))
        .galley(
            Pos2::new(left, rect.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
    rect.max.x = (left - 6.0).max(rect.left());
    rect
}

pub fn agent_state_label(state: AgentState) -> &'static str {
    match state {
        AgentState::Idle => "Idle",
        AgentState::Working => "Working",
        AgentState::NeedsInput => "Needs input",
        AgentState::Done => "Done",
        AgentState::Error => "Error",
        AgentState::Paused => "Paused",
        AgentState::Unknown => "Unknown",
    }
}

fn description(row: &Row) -> String {
    describe(row, true)
}

fn row_tooltip(response: egui::Response, row: &Row, suffix: &str, source: Option<&str>) {
    let metadata = match row.target {
        Target::Pane { .. } => row.metadata.as_deref(),
        _ => None,
    };
    let mut tooltip = egui::Tooltip::for_enabled(&response);
    // egui hides tooltips during a scroll gesture, even inside their own scroll area.
    if metadata.is_some()
        && response.is_tooltip_open()
        && let Some(area) =
            egui::AreaState::load(&response.ctx, egui::Tooltip::tooltip_id(response.id, 0))
        && response.ctx.input(|input| {
            input
                .pointer
                .hover_pos()
                .is_some_and(|point| area.rect().contains(point))
        })
    {
        tooltip.popup = tooltip.popup.open(true);
    }
    let shown = tooltip.show(|ui| {
        let mut description = describe(row, metadata.is_none());
        description.push_str(suffix);
        if let Some(source) = source {
            description.push('\n');
            description.push_str(source);
        }
        ui.set_max_width(ui.spacing().tooltip_width);
        ui.label(description);
        if let Some(metadata) = metadata {
            egui::ScrollArea::vertical()
                .max_height(280.0)
                .show(ui, |ui| {
                    ui.label(metadata_text(metadata));
                });
        }
    });
    if metadata.is_some() && let Some(shown) = shown {
        response.ctx.data_mut(|data| {
            data.insert_temp(shown.response.layer_id.id, response.layer_id);
        });
    }
}

fn metadata_text(metadata: &rustty::vt::pane_metadata::PaneMetadata) -> String {
    use rustty::vt::pane_metadata::Context;

    fn pair(text: &mut String, key: &str, value: &str) {
        fn value_text(text: &mut String, value: &str) {
            for ch in value.chars() {
                if ch.is_control()
                    || matches!(ch, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                {
                    text.extend(ch.escape_debug());
                } else {
                    text.push(ch);
                }
            }
        }

        text.push_str("\n  ");
        value_text(text, key);
        text.push_str(": ");
        value_text(text, value);
    }

    fn context_fields(text: &mut String, context: &Context) {
        pair(text, "id", &context.id);
        for (key, value) in &context.fields {
            pair(text, key, value);
        }
    }

    let mut sections = Vec::new();
    if !metadata.contexts().is_empty() {
        let mut text = String::from("Contexts (OSC 3008)");
        for (index, context) in metadata.contexts().iter().enumerate() {
            if index != 0 {
                text.push('\n');
            }
            context_fields(&mut text, context);
        }
        sections.push(text);
    }
    if let Some(context) = metadata.last_ended_context() {
        let mut text = String::from("Last ended context (OSC 3008)");
        context_fields(&mut text, context);
        sections.push(text);
    }
    if !metadata.program_status().is_empty() {
        let mut text = String::from("Program status (OSC 7501)");
        for (index, report) in metadata.program_status().query().into_iter().enumerate() {
            if index != 0 {
                text.push('\n');
            }
            pair(
                &mut text,
                "id",
                if report.id.is_empty() {
                    "(root)"
                } else {
                    report.id
                },
            );
            pair(&mut text, "state", report.state.as_str());
            if let Some(kind) = report.kind {
                pair(&mut text, "kind", kind.as_str());
            }
            if let Some(progress) = report.progress {
                pair(&mut text, "progress", &format!("{progress}%"));
            }
            for (key, value) in [
                ("app", report.app),
                ("title", report.title),
                ("msg", report.msg),
            ] {
                if !value.is_empty() {
                    pair(&mut text, key, value);
                }
            }
        }
        sections.push(text);
    }
    if !metadata.user_vars().is_empty() {
        let mut text = String::from("User variables (OSC 1337)");
        for (key, value) in metadata.user_vars() {
            pair(&mut text, key, value);
        }
        sections.push(text);
    }
    sections.join("\n\n")
}

fn describe(row: &Row, program_summary: bool) -> String {
    let kind = match row.target {
        Target::Window(_) => "Window",
        Target::Tab(_) => "Tab",
        Target::Quad { .. } => "Quad",
        Target::Pane { .. } => "Panel",
    };
    let mut description = format!("{kind}: {}", row.label);
    if !row.metadata_icons.is_empty() {
        description.push(' ');
        description.push_str(&row.metadata_icons);
    }
    if row.explicit_quad_root {
        description.push_str(" · Explicit quad root");
    }
    if let Some((_, status)) = &row.program_status {
        if program_summary {
            description.push('\n');
            description.push_str(status);
        }
    } else if let Some(state) = row.agent_state {
        description.push_str(" · Agent: ");
        description.push_str(agent_state_label(state));
    }
    if row.working > 0 {
        description.push_str(&format!(" · {} running", row.working));
    }
    if row.tmuxx.is_some() {
        description.push_str(" · tmuxx");
    }
    if let Some(index) = row.tab_index {
        description.push_str(&format!(" · Cmd+{}", index + 1));
    }
    match row.zoom {
        Zoom::None => {}
        Zoom::Quad => description.push_str(" · Quad-zoom"),
        Zoom::Pane => description.push_str(" · Zoom"),
        Zoom::PaneInQuad => description.push_str(" · Zoom within quad-zoom"),
    }
    if row.focused {
        description.push_str(" · Focused");
    } else if row.ancestor {
        description.push_str(" · Contains focused panel");
    }
    description
}

fn rgb([r, g, b]: [u8; 3]) -> Color32 {
    Color32::from_rgb(r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_contents_promotes_pinned_branches_and_selects_their_children() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows()[2..].to_vec();
        rows[0].explicit_quad_root = true;
        for row in &mut rows {
            row.depth -= 2;
        }
        let mut other = rows[1].clone();
        other.target = Target::Pane { tab: 1, pane: 4 };
        other.label = "Unpinned".into();
        other.depth = 0;
        other.focused = false;
        rows.insert(0, other);
        let draw = |events| {
            let mut selected = None;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 240.0))),
                    focused: true,
                    events,
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        selected = tab_contents(ui, &rows, &[3], [210, 110, 70]);
                    });
                },
            );
            output.textures_delta.clear();
            (output, selected)
        };
        let click = |point| {
            let mut selected = None;
            for pressed in [true, false] {
                let (_, target) = draw(vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]);
                selected = target.or(selected);
            }
            selected
        };
        draw(Vec::new());
        let (output, _) = draw(Vec::new());
        let pinned_group = format!("{} · Contains pinned panels", description(&rows[1]));
        assert!(pinned_group.contains("Explicit quad root"));
        assert!(
            node(&output, &pinned_group).unwrap().bounds().unwrap().y0
                < node(&output, &description(&rows[0]))
                    .unwrap()
                    .bounds()
                    .unwrap()
                    .y0
        );
        assert!(node(&output, &format!("{} · Pinned", description(&rows[2]))).is_none());
        let disclosure = node(&output, &format!("Expand {}", description(&rows[1])))
            .unwrap()
            .bounds()
            .unwrap();
        assert_eq!(
            click(Pos2::new(
                (disclosure.x0 + disclosure.x1) as f32 / 2.0,
                (disclosure.y0 + disclosure.y1) as f32 / 2.0
            )),
            None
        );
        let (output, _) = draw(Vec::new());
        assert!(node(&output, &pinned_group).is_some());
        let panel = node(&output, &format!("{} · Pinned", description(&rows[2])))
            .unwrap()
            .bounds()
            .unwrap();
        assert_eq!(
            click(Pos2::new(
                (panel.x0 + panel.x1) as f32 / 2.0,
                (panel.y0 + panel.y1) as f32 / 2.0
            )),
            Some(rows[2].target)
        );
        assert!(output.shapes.iter().any(|shape| matches!(&shape.shape,
            egui::Shape::Text(text) if text.galley.text() == "Rustty")));
    }

    #[test]
    fn tab_contents_keeps_deep_rows_reachable_in_narrow_windows() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let template = rows()[2].clone();
        let rows: Vec<_> = (0..12)
            .map(|depth| Row {
                target: Target::Quad {
                    tab: 1,
                    node: depth as Id + 10,
                },
                depth,
                label: format!("Quad {depth}"),
                ..template.clone()
            })
            .collect();
        let mut expansion = Expansion::default();
        expansion.sync(&rows);
        expansion.toggle(&rows, 0, true);
        for _ in 0..2 {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(160.0, 600.0))),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        ui.data_mut(|data| {
                            data.insert_temp(
                                ui.id().with("tab-outline-expansion"),
                                expansion.clone(),
                            )
                        });
                        tab_contents(ui, &rows, &[], [210, 110, 70]);
                    });
                },
            );
            output.textures_delta.clear();
            for row in &rows {
                let bounds = node(&output, &description(row)).unwrap().bounds().unwrap();
                assert!(bounds.x1 - bounds.x0 >= 80.0, "{bounds:?}");
                assert!(bounds.x0 >= 0.0 && bounds.x1 <= 160.0, "{bounds:?}");
            }
        }
    }

    #[test]
    fn quad_root_icons_keep_small_bounds_positive_and_skip_empty_bounds() {
        let context = egui::Context::default();
        for size in [
            Vec2::splat(16.0),
            Vec2::splat(1.0),
            Vec2::new(5.5, 20.0),
            Vec2::new(20.0, 5.5),
            Vec2::ZERO,
            Vec2::new(0.0, 20.0),
            Vec2::new(20.0, 0.0),
            Vec2::splat(-1.0),
        ] {
            let rect = Rect::from_min_size(Pos2::new(10.0, 10.0), size);
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                paint_quad_root(ui.painter(), rect, Color32::WHITE);
            });
            output.textures_delta.clear();
            let rectangles: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect) => Some(rect.rect),
                    _ => None,
                })
                .collect();
            assert_eq!(rectangles.len(), if rect.is_positive() { 2 } else { 0 });
            assert!(
                rectangles
                    .iter()
                    .all(|bounds| { bounds.is_positive() && rect.contains_rect(*bounds) })
            );
            if size == Vec2::splat(16.0) {
                assert_eq!(rectangles[1], rect.shrink(2.5));
            }
        }
    }

    #[test]
    fn quad_icons_match_panel_geometry_without_fills_or_an_extra_square() {
        let context = egui::Context::default();
        let icon = Rect::from_min_size(Pos2::new(10.0, 10.0), Vec2::splat(ICON_SIZE));
        let mut row = rows()[2].clone();
        for position in [
            crate::workspace::Rect::UNIT,
            crate::workspace::Rect {
                x: 0.5,
                width: 0.5,
                ..crate::workspace::Rect::UNIT
            },
            crate::workspace::Rect {
                x: 0.2,
                y: 0.5,
                width: 0.3,
                height: 0.5,
            },
        ] {
            row.rect = position;
            for zoom in [Zoom::None, Zoom::Quad] {
                row.zoom = zoom;
                let draw = |target, explicit_quad_root| {
                    let mut row = row.clone();
                    row.target = target;
                    row.explicit_quad_root = explicit_quad_root;
                    assert_eq!(
                        description(&row).contains("Explicit quad root"),
                        explicit_quad_root
                    );
                    let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                        paint_icon(ui.painter(), icon, &row, Color32::WHITE);
                    });
                    output.textures_delta.clear();
                    output
                };
                let quad = draw(Target::Quad { tab: 1, node: 2 }, false);
                let root = draw(Target::Quad { tab: 1, node: 2 }, true);
                let panel = draw(Target::Pane { tab: 1, pane: 3 }, false);
                let rectangles = |output: &egui::FullOutput| {
                    output
                        .shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            egui::Shape::Rect(rect) => Some(rect.clone()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                };
                let quad_rects = rectangles(&quad);
                let root_rects = rectangles(&root);
                let panel_rects = rectangles(&panel);
                assert_eq!(root_rects.len(), 3);
                assert_eq!(root_rects[0].rect, icon.shrink(0.5));
                assert_eq!(&root_rects[1..], quad_rects.as_slice());
                assert_eq!(root_rects[0].fill, Color32::TRANSPARENT);
                assert_eq!(quad_rects.len(), 2);
                assert_eq!(panel_rects.len(), 2);
                for (quad, panel) in quad_rects.iter().zip(&panel_rects) {
                    assert_eq!(quad.rect, panel.rect);
                    assert_eq!(quad.fill, Color32::TRANSPARENT);
                    assert_eq!(quad.stroke.color, Color32::WHITE);
                    assert_eq!(quad.stroke.width, 1.0);
                }
                assert_eq!(panel_rects[1].fill, Color32::WHITE);
                let brackets = |output: &egui::FullOutput| {
                    output
                        .shapes
                        .iter()
                        .filter_map(|shape| match &shape.shape {
                            egui::Shape::LineSegment { points, stroke } => Some((*points, *stroke)),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                };
                assert_eq!(brackets(&quad), brackets(&root));
                assert_eq!(brackets(&quad), brackets(&panel));
                assert_eq!(
                    brackets(&quad).len(),
                    if zoom == Zoom::None { 0 } else { 8 }
                );
            }
        }
    }

    fn rows() -> Vec<Row> {
        vec![
            Row {
                target: Target::Window(10),
                depth: 0,
                label: "Window 1 · Work".into(),
                tab_index: None,
                rect: crate::workspace::Rect::UNIT,
                quick: false,
                focused: false,
                ancestor: true,
                color: Some([210, 110, 70]),
                zoom: Zoom::None,
                tmuxx: None,
                working: 0,
                agent_state: None,
                program_status: None,
                metadata: None,
                metadata_icons: String::new(),
                explicit_quad_root: false,
            },
            Row {
                target: Target::Tab(1),
                depth: 1,
                label: "Work".into(),
                tab_index: Some(0),
                rect: crate::workspace::Rect::UNIT,
                quick: false,
                focused: false,
                ancestor: true,
                color: Some([210, 110, 70]),
                zoom: Zoom::PaneInQuad,
                tmuxx: None,
                working: 0,
                agent_state: None,
                program_status: None,
                metadata: None,
                metadata_icons: String::new(),
                explicit_quad_root: false,
            },
            Row {
                target: Target::Quad { tab: 1, node: 2 },
                depth: 2,
                label: "Rustty".into(),
                tab_index: None,
                rect: crate::workspace::Rect {
                    width: 0.5,
                    height: 0.5,
                    ..crate::workspace::Rect::UNIT
                },
                quick: false,
                focused: false,
                ancestor: true,
                color: Some([210, 110, 70]),
                zoom: Zoom::Quad,
                tmuxx: None,
                working: 0,
                agent_state: None,
                program_status: None,
                metadata: None,
                metadata_icons: String::new(),
                explicit_quad_root: false,
            },
            Row {
                target: Target::Pane { tab: 1, pane: 3 },
                depth: 3,
                label: "Tests".into(),
                tab_index: None,
                rect: crate::workspace::Rect {
                    x: 0.5,
                    y: 0.5,
                    width: 0.5,
                    height: 0.5,
                },
                quick: false,
                focused: true,
                ancestor: false,
                color: Some([210, 110, 70]),
                zoom: Zoom::PaneInQuad,
                tmuxx: None,
                working: 0,
                agent_state: None,
                program_status: None,
                metadata: None,
                metadata_icons: String::new(),
                explicit_quad_root: false,
            },
        ]
    }

    fn frame(
        context: &egui::Context,
        rows: &[Row],
        events: Vec<egui::Event>,
        crumbs: bool,
    ) -> (egui::FullOutput, Option<Target>) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 240.0))),
            focused: true,
            events,
            ..Default::default()
        };
        let mut target = None;
        let mut output = context.run_ui(input, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                target = if crumbs {
                    breadcrumb(ui, rows, 140.0)
                } else {
                    contents(
                        ui,
                        rows,
                        &[],
                        &mut SearchState::default(),
                        [210, 110, 70],
                        &mut false,
                    )
                    .selected
                };
            });
        });
        output.textures_delta.clear();
        (output, target)
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn metadata_icons_keep_native_color_after_panel_names() {
        let context = egui::Context::default();
        let mut rows = rows();
        rows.remove(2);
        let panel = &mut rows[2];
        panel.depth = 2;
        panel.label = "worktree.feature-with-a-long-name".repeat(5);
        panel.metadata_icons = "🔴 🟢".into();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 240.0))),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    contents(
                        ui,
                        &rows,
                        &[],
                        &mut SearchState::default(),
                        [210, 110, 70],
                        &mut false,
                    );
                });
            },
        );
        let label = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == rows[2].label => Some(text),
                _ => None,
            })
            .expect("panel label");
        let images = |output: &egui::FullOutput| {
            output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Mesh(mesh) => {
                        Some((mesh.texture_id, mesh.calc_bounds(), shape.clip_rect))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(label.galley.elided);
        let painted = images(&output);
        assert_eq!(painted.len(), 2);
        let mut right = label.pos.x + label.galley.size().x;
        for (primary, (id, rect, clip)) in painted.into_iter().enumerate() {
            assert!(rect.left() >= right && rect.right() <= clip.right());
            right = rect.right();
            let delta = &output.textures_delta.set[&id][0];
            let egui::ImageData::Color(image) = &delta.image;
            assert!(
                image.pixels.iter().any(|pixel| {
                    let channels = pixel.to_array();
                    channels[3] > 128
                        && (0..3).all(|idx| {
                            idx == primary || channels[primary] > channels[idx].saturating_add(32)
                        })
                }),
                "missing native {} color",
                ["red", "green"][primary]
            );
        }

        output.textures_delta.clear();
        rows[2].label = "i".into();
        rows.push(Row {
            target: Target::Pane { tab: 1, pane: 4 },
            label: "Sibling".into(),
            focused: false,
            metadata_icons: "🟢".into(),
            ..rows[2].clone()
        });
        let (output, _) = pin_frame(&context, &rows, &[3], Vec::new());
        let pin = context
            .read_response(egui::Id::new(("outliner-pin-drop", 3_u64)))
            .unwrap()
            .rect;
        let pinned: Vec<_> = images(&output)
            .into_iter()
            .filter(|(_, rect, _)| pin.contains(rect.center()))
            .collect();
        let [_, (_, green, _), (_, sibling, _)] = pinned.as_slice() else {
            panic!("expected two pane icons and one sibling icon");
        };
        assert!(
            pinned
                .iter()
                .all(|(_, rect, clip)| rect.right() <= clip.right())
        );
        let gap = sibling.left() - green.right();
        assert!(
            (0.0..=5.0).contains(&gap),
            "pinned metadata icon gap: {gap}"
        );
    }

    #[test]
    fn tmuxx_tag_names_the_toolbar_session_but_keeps_window_rows_compact() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        let has_tag = |output: &egui::FullOutput| {
            output.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "tmuxx" && !text.galley.elided))
        };
        frame(&context, &rows, Vec::new(), false);
        assert!(!has_tag(&frame(&context, &rows, Vec::new(), false).0));
        rows[0].tmuxx = Some("tmuxx · local".into());
        assert!(has_tag(&frame(&context, &rows, Vec::new(), false).0));
        assert!(description(&rows[0]).contains("tmuxx"));
        let label = "tmuxx · work · build";
        let tooltip = "Session: work\ntmuxx · SSH · me@build.example.com";
        let mut output = context.run_ui(egui::RawInput::default(), |ui| {
            let width = tmuxx_tag_width(ui, label, ui.available_width());
            assert!((TMUXX_TAG_WIDTH..220.0).contains(&width));
            tmuxx_tag(ui, label, tooltip, width);
        });
        output.textures_delta.clear();
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape,
            egui::Shape::Text(text) if text.galley.text() == label && !text.galley.elided
        )));
        let tag = output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, node)| node.value() == Some(tooltip))
            .map(|(_, node)| node)
            .unwrap();
        assert_eq!(tag.role(), egui::accesskit::Role::Label);
        assert!(!tag.supports_action(egui::accesskit::Action::Click));
    }

    #[test]
    fn tmuxx_tag_elides_long_names_within_the_available_width() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let label = format!("tmuxx · {} · remote", "開発 🦀 café ".repeat(20));
        let tooltip = format!("Session: {label}\ntmuxx · SSH · me@remote.example.com");
        for max_width in [1000.0_f32, 132.0, 30.0] {
            let width = max_width.min(220.0);
            let mut output = context.run_ui(egui::RawInput::default(), |ui| {
                assert_eq!(tmuxx_tag_width(ui, &label, max_width), width);
                tmuxx_tag(ui, &label, &tooltip, width);
            });
            output.textures_delta.clear();
            let tag = output
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes
                .iter()
                .find(|(_, node)| node.value() == Some(tooltip.as_str()))
                .map(|(_, node)| node)
                .unwrap();
            assert_eq!(tag.bounds().unwrap().width(), f64::from(width));
            let text = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == label => Some(text),
                    _ => None,
                })
                .unwrap();
            assert!(text.galley.elided);
            assert_eq!(text.galley.rows.len(), 1);
            assert!(text.galley.size().x <= width - 12.0);
        }
    }

    #[test]
    fn working_counts_stay_visible_on_expanded_quads_and_clear_at_zero() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        for (index, row) in rows.iter_mut().enumerate() {
            row.working = [3, 2, 1, 1][index];
            row.label = format!("Level {index} {}", "long directory name ".repeat(10));
        }
        rows[0].tmuxx = Some("tmuxx · remote".into());
        frame(&context, &rows, Vec::new(), false);
        for open in [false, true] {
            let (output, _) = frame(&context, &rows, Vec::new(), false);
            let badges: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text().starts_with("▶ ") => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(badges.len(), if open { 4 } else { 3 });
            for (row, badge) in rows.iter().zip(&badges) {
                assert_eq!(badge.galley.text(), format!("▶ {}", row.working));
                assert!(bounds(&output, row).contains_rect(badge.visual_bounding_rect()));
                assert!(description(row).contains(&format!("{} running", row.working)));
                if let Some(label) = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == row.label => Some(text),
                    _ => None,
                }) {
                    assert!(label.visual_bounding_rect().right() < badge.pos.x);
                }
                let color = if row.focused {
                    rgb(TabAccent::new(row.color, [210, 110, 70]).foreground)
                } else {
                    context.global_style().visuals.weak_text_color()
                };
                assert_eq!(badge.galley.job.sections[0].format.color, color);
            }
            let tag = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "tmuxx" => Some(text),
                    _ => None,
                })
                .unwrap();
            assert!(badges[0].visual_bounding_rect().right() < tag.pos.x);
            let disclosure = context
                .read_response(egui::Id::new(("outliner-disclosure", rows[2].target)))
                .unwrap()
                .rect;
            assert_eq!(click(&context, &rows, disclosure.center(), false), None);
        }
        for row in &mut rows {
            row.working = 0;
        }
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        assert!(!output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text().starts_with("▶ ")
        )));
    }

    #[test]
    fn working_counts_follow_individual_search_results_and_pinned_panes() {
        let context = egui::Context::default();
        let mut rows = rows();
        for row in &mut rows {
            row.working = if matches!(row.target, Target::Pane { .. }) {
                1
            } else {
                2
            };
        }
        rows.push(Row {
            target: Target::Pane { tab: 1, pane: 4 },
            ..rows[3].clone()
        });
        let mut search = SearchState::default();
        search.start();
        search.query = "Tests".into();
        search_frame(&context, &rows, &[], &mut search, Default::default());
        let (output, _, _) = search_frame(&context, &rows, &[], &mut search, Default::default());
        assert_eq!(
            output
                .shapes
                .iter()
                .filter(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == "▶ 1"
                ))
                .count(),
            2
        );
        let mut output = context.run_ui(egui::RawInput::default(), |ui| {
            pins(
                ui,
                &pinned_paths(&rows, &[3]),
                &[3],
                [210, 110, 70],
                &panel_status_groups(&rows),
            );
        });
        output.textures_delta.clear();
        assert_eq!(
            output
                .shapes
                .iter()
                .filter(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == "▶ 1"
                ))
                .count(),
            1
        );
    }

    fn node<'a>(output: &'a egui::FullOutput, label: &str) -> Option<&'a egui::accesskit::Node> {
        output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label))
            .map(|(_, node)| node)
    }

    fn bounds(output: &egui::FullOutput, row: &Row) -> Rect {
        let bounds = node(output, &description(row))
            .expect("accessible row")
            .bounds()
            .unwrap();
        Rect::from_min_max(
            Pos2::new(bounds.x0 as f32, bounds.y0 as f32),
            Pos2::new(bounds.x1 as f32, bounds.y1 as f32),
        )
    }

    fn click(context: &egui::Context, rows: &[Row], pos: Pos2, crumbs: bool) -> Option<Target> {
        click_with_modifiers(context, rows, pos, crumbs, egui::Modifiers::NONE)
    }

    fn click_with_modifiers(
        context: &egui::Context,
        rows: &[Row],
        pos: Pos2,
        crumbs: bool,
        modifiers: egui::Modifiers,
    ) -> Option<Target> {
        frame(
            context,
            rows,
            vec![
                egui::Event::ModifiersChanged(modifiers),
                egui::Event::PointerMoved(pos),
            ],
            crumbs,
        );
        let mut target = None;
        for pressed in [true, false] {
            target = frame(
                context,
                rows,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers,
                }],
                crumbs,
            )
            .1
            .or(target);
        }
        target
    }

    fn pin_frame(
        context: &egui::Context,
        rows: &[Row],
        pins: &[Id],
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, Output) {
        let mut result = Output::default();
        let mut output = context.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 420.0))),
                focused: true,
                events,
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    result = contents(
                        ui,
                        rows,
                        pins,
                        &mut SearchState::default(),
                        [210, 110, 70],
                        &mut false,
                    );
                });
            },
        );
        output.textures_delta.clear();
        // Pin command tests ignore passive hits; hover routing has its own coverage.
        result.hovered = None;
        (output, result)
    }

    fn search_frame(
        context: &egui::Context,
        rows: &[Row],
        pins: &[Id],
        search: &mut SearchState,
        mut input: egui::RawInput,
    ) -> (egui::FullOutput, Output, egui::Id) {
        input
            .screen_rect
            .get_or_insert(Rect::from_min_size(Pos2::ZERO, Vec2::new(400.0, 420.0)));
        let mut result = Output::default();
        let mut scroll_id = egui::Id::NULL;
        let mut output = context.run_ui(input, |root| {
            egui::CentralPanel::default().show(root, |ui| {
                result = contents(ui, rows, pins, search, [210, 110, 70], &mut false);
                scroll_id = ui.make_persistent_id(egui::IdSalt::new(
                    if search.open || search.agents_only {
                        "outliner-search-results"
                    } else {
                        "outliner-rows"
                    },
                ));
            });
        });
        output.textures_delta.clear();
        (output, result, scroll_id)
    }

    fn search_click(
        context: &egui::Context,
        rows: &[Row],
        search: &mut SearchState,
        pos: Pos2,
    ) -> Output {
        let mut result = Output::default();
        for event in [
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ] {
            result = search_frame(
                context,
                rows,
                &[],
                search,
                egui::RawInput {
                    events: vec![event],
                    ..Default::default()
                },
            )
            .1;
        }
        result
    }

    fn navigation_rows() -> Vec<Row> {
        let mut rows = rows();
        for (pane, label) in [(4, "Tasks"), (5, "Tracks")] {
            rows.push(Row {
                target: Target::Pane { tab: 1, pane },
                label: label.into(),
                focused: false,
                ..rows[3].clone()
            });
        }
        rows
    }

    fn control_key(key: egui::Key, repeat: bool) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat,
            modifiers: egui::Modifiers::CTRL,
        }
    }

    #[test]
    fn outliner_hover_shows_metadata_on_panel_rows_only() {
        let context = egui::Context::default();
        context.global_style_mut(|style| {
            style.interaction.tooltip_delay = 0.0;
            style.interaction.show_tooltips_only_when_still = false;
        });
        let mut terminal = rustty::vt::Terminal::new(20, 4, 0);
        terminal.program_status_events = true;
        terminal.feed(
            concat!(
                "\x1b]3008;start=job;user=remote\x1b\\",
                "\x1b]7501;state=working:id=job:progress=40\x07",
                "\x1b]1337;SetUserVar=user=bG9jYWwKbm93\x07"
            )
            .as_bytes(),
        );
        let mut rows = rows();
        rows.remove(2);
        rows[2].depth = 2;
        for row in &mut rows {
            row.metadata = Some(terminal.pane_metadata());
        }
        let mut search = SearchState::default();
        let mut time = 1.0;
        let mut paint = |position: Option<Pos2>| {
            time += 1.0;
            search_frame(
                &context,
                &rows,
                &[],
                &mut search,
                egui::RawInput {
                    time: Some(time),
                    events: position
                        .map(egui::Event::PointerMoved)
                        .into_iter()
                        .collect(),
                    ..Default::default()
                },
            )
            .0
        };
        let has_metadata = |paint: &egui::FullOutput| {
            paint.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(text)
                if text.galley.text().contains("Contexts (OSC 3008)\n  id: job\n  user: remote")
                    && text.galley.text().contains("Program status (OSC 7501)\n  id: job\n  state: working\n  progress: 40%")
                    && text.galley.text().contains("User variables (OSC 1337)\n  user: local\\nnow")))
        };
        assert!(!has_metadata(&paint(None)));
        for (index, expected) in [(1, false), (2, true), (0, false)] {
            let pos = context
                .read_response(egui::Id::new(("outliner-row", rows[index].target)))
                .unwrap()
                .rect
                .center();
            paint(Some(pos));
            paint(None);
            assert_eq!(has_metadata(&paint(None)), expected, "row {index}");
        }
    }

    #[test]
    fn hover_reports_navigation_items_without_selecting_and_survives_modifier_changes() {
        for mode in ["tree", "pins", "agents", "search"] {
            let context = egui::Context::default();
            context.enable_accesskit();
            let mut rows = navigation_rows();
            rows[4].label = rows[3].label.clone();
            rows[3].agent_state = Some(rustty::vt::agent::State::Working);
            rows[4].agent_state = Some(rustty::vt::agent::State::Working);
            let pins = if mode == "pins" { vec![3] } else { vec![] };
            let mut search = SearchState {
                agents_only: mode == "agents",
                open: mode == "search",
                query: if mode == "search" {
                    "Tests".into()
                } else {
                    String::new()
                },
                ..Default::default()
            };
            let (paint, _, _) =
                search_frame(&context, &rows, &pins, &mut search, Default::default());
            let (target, position) = if mode == "pins" {
                let bounds = node(&paint, &description(&rows[3]))
                    .unwrap()
                    .bounds()
                    .unwrap();
                (
                    rows[3].target,
                    Pos2::new(
                        (bounds.x0 + bounds.x1) as f32 / 2.0,
                        (bounds.y0 + bounds.y1) as f32 / 2.0,
                    ),
                )
            } else {
                let (target, id) = if mode == "tree" {
                    (
                        rows[2].target,
                        egui::Id::new(("outliner-row", rows[2].target)),
                    )
                } else {
                    (
                        rows[4].target,
                        egui::Id::new(("outliner-search-result", 4_u64)),
                    )
                };
                (target, context.read_response(id).unwrap().rect.center())
            };
            for modifiers in [
                egui::Modifiers::NONE,
                egui::Modifiers::ALT,
                egui::Modifiers::COMMAND,
            ] {
                let (paint, output, _) = search_frame(
                    &context,
                    &rows,
                    &pins,
                    &mut search,
                    egui::RawInput {
                        events: if modifiers != egui::Modifiers::NONE {
                            vec![egui::Event::ModifiersChanged(modifiers)]
                        } else {
                            vec![
                                egui::Event::ModifiersChanged(modifiers),
                                egui::Event::PointerMoved(position),
                            ]
                        },
                        ..Default::default()
                    },
                );
                assert_eq!(
                    output.hovered,
                    Some(target),
                    "{mode}: stationary modifier changes keep the hit"
                );
                assert_eq!(output.selected, None);
                assert_eq!(output.preview, None);
                let modifier = if cfg!(target_os = "macos") {
                    "Cmd"
                } else {
                    "Ctrl"
                };
                let label = if modifiers.command {
                    "preview"
                } else {
                    "hover"
                };
                let hint = format!("{modifier}: {label}");
                assert!(paint.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == hint
                )));
            }
            let (_, output, _) = search_frame(
                &context,
                &rows,
                &pins,
                &mut search,
                egui::RawInput {
                    events: vec![egui::Event::PointerGone],
                    ..Default::default()
                },
            );
            assert_eq!(output.hovered, None, "{mode}: leaving clears the hit");
        }
    }

    #[test]
    fn command_hover_focus_does_not_scroll_the_tree_under_the_pointer() {
        let context = egui::Context::default();
        let template = rows().pop().unwrap();
        let mut rows: Vec<_> = (0..30)
            .map(|pane| Row {
                target: Target::Pane { tab: 1, pane },
                depth: 0,
                focused: pane == 0,
                ..template.clone()
            })
            .collect();
        let mut search = SearchState::default();
        let (_, _, id) = search_frame(&context, &rows, &[], &mut search, Default::default());
        rows[0].focused = false;
        rows[29].focused = true;
        for modifiers in [egui::Modifiers::COMMAND, egui::Modifiers::NONE] {
            search_frame(
                &context,
                &rows,
                &[],
                &mut search,
                egui::RawInput {
                    events: vec![egui::Event::ModifiersChanged(modifiers)],
                    ..Default::default()
                },
            );
            assert_eq!(
                egui::scroll_area::State::load(&context, id)
                    .unwrap()
                    .offset
                    .y,
                0.0
            );
        }
        rows[29].focused = false;
        rows[28].focused = true;
        search_frame(&context, &rows, &[], &mut search, Default::default());
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert!(
            egui::scroll_area::State::load(&context, id)
                .unwrap()
                .offset
                .y
                > 0.0
        );
    }

    #[test]
    fn filters_share_ancestors_while_keeping_each_panel_selectable() {
        for agents_only in [false, true] {
            for query in ["", "Same"] {
                let context = egui::Context::default();
                let mut rows = navigation_rows();
                rows.truncate(5);
                for row in &mut rows[3..] {
                    row.agent_state = agents_only.then_some(rustty::vt::agent::State::Working);
                    row.label = "Same panel".into();
                }
                let mut search = SearchState {
                    open: !agents_only || !query.is_empty(),
                    agents_only,
                    query: query.into(),
                    ..Default::default()
                };
                let (output, interaction, _) =
                    search_frame(&context, &rows, &[], &mut search, Default::default());
                assert_eq!(interaction, Output::default());
                assert_eq!(search.selected_pane, None);
                let rects = [3_u64, 4].map(|pane| {
                    context
                        .read_response(egui::Id::new(("outliner-search-result", pane)))
                        .expect("every matching panel has its own row")
                        .rect
                });
                assert_eq!(rects[0].height(), ROW_HEIGHT);
                assert_eq!(rects[1].top() - rects[0].top(), ROW_HEIGHT + 2.0);
                assert_eq!(rects[0].left(), rects[1].left());
                let grouped = agents_only || !query.is_empty();
                let disclosure =
                    context.read_response(egui::Id::new(("outliner-disclosure", Target::Tab(1))));
                assert_eq!(disclosure.is_some(), grouped);
                assert_eq!(
                    output
                        .shapes
                        .iter()
                        .filter(|shape| matches!(
                            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Work"
                        ))
                        .count(),
                    if grouped { 1 } else { 2 },
                    "a shared tab has one label while filtering"
                );
                assert_eq!(
                    search_click(&context, &rows, &mut search, rects[1].center()).selected,
                    Some(Target::Pane { tab: 1, pane: 4 }),
                );
            }
        }
    }

    #[test]
    fn agent_filter_keeps_all_pins_visible_even_without_matches() {
        for query in ["", "No match"] {
            let context = egui::Context::default();
            let mut rows = navigation_rows();
            rows[3].agent_state = Some(rustty::vt::agent::State::Working);
            rows[4].agent_state = Some(AgentState::Error);
            let mut search = SearchState {
                agents_only: true,
                agent_states: vec![AgentState::Error],
                open: !query.is_empty(),
                query: query.into(),
                ..Default::default()
            };
            let (output, _, _) =
                search_frame(&context, &rows, &[5, 3], &mut search, Default::default());
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Pinned"
            )));
            let pins = [5_u64, 3].map(|pane| {
                context
                    .read_response(egui::Id::new(("outliner-pin-number", pane)))
                    .expect("agent filtering keeps every pin")
                    .rect
            });
            assert!(pins[0].top() < pins[1].top(), "pin order stays unchanged");
            assert!(
                context
                    .read_response(egui::Id::new(("outliner-search-result", 5_u64)))
                    .is_none()
            );
        }
    }

    #[test]
    fn keep_open_is_available_with_all_agent_filters_in_a_narrow_outliner() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let panel = rows().pop().unwrap();
        let rows = AGENT_STATES.map(|state| Row {
            agent_state: Some(state),
            ..panel.clone()
        });
        let mut search = SearchState {
            agents_only: true,
            ..Default::default()
        };
        let mut keep_open = false;
        let mut frame = |events| {
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(220.0, 300.0))),
                    events,
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        assert!(!header(ui, &rows, true, &mut search, &mut keep_open));
                    });
                },
            );
            output.textures_delta.clear();
            assert!(search.agents_only);
            (output, keep_open)
        };
        let (output, enabled) = frame(Vec::new());
        assert!(!enabled);
        let (id, node) = output
            .platform_output
            .accesskit_update
            .unwrap()
            .nodes
            .into_iter()
            .find(|(_, node)| node.label() == Some("Keep open"))
            .unwrap();
        assert!(node.bounds().unwrap().x1 <= 220.0);
        for enabled in [true, false] {
            let (_, keep_open) = frame(vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: id,
                    data: None,
                },
            )]);
            assert_eq!(keep_open, enabled);
        }
    }

    #[test]
    fn agent_filter_combines_with_search_and_remains_available_without_matches_or_pins() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = navigation_rows();
        rows[3].agent_state = Some(rustty::vt::agent::State::Working);
        rows[4].agent_state = Some(rustty::vt::agent::State::Working);
        let mut search = SearchState {
            agents_only: true,
            ..Default::default()
        };
        let (output, _, _) = search_frame(&context, &rows, &[], &mut search, Default::default());
        for (pane, visible) in [(3, true), (4, true), (5, false)] {
            assert_eq!(
                context
                    .read_response(egui::Id::new(("outliner-search-result", pane)))
                    .is_some(),
                visible,
            );
        }
        let filter_id = egui::Id::new("outliner-agent-filter");
        let label = "Show only panels with agents";
        let node = &output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(label))
            .unwrap()
            .1;
        assert_eq!(node.role(), egui::accesskit::Role::Button);
        assert_eq!(node.toggled(), Some(egui::accesskit::Toggled::True));
        assert!(!output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == label
        )));

        search.start();
        search.query = "Tracks".into();
        let (output, _, _) = search_frame(&context, &rows, &[], &mut search, Default::default());
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "No matching panels"
        )));
        search.close();
        assert!(search.agents_only);
        for row in &mut rows {
            row.agent_state = None;
        }
        let (output, _, _) = search_frame(&context, &rows, &[], &mut search, Default::default());
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text) if text.galley.text() == "No matching panels"
        )));
        let filter = context.viewport(|view| view.prev_pass.widgets.get(filter_id).unwrap().rect);
        assert!(filter.right() > 380.0);
        assert_eq!(
            search_click(&context, &rows, &mut search, filter.center()),
            Output::default()
        );
        assert!(!search.agents_only);
        context.memory_mut(|memory| memory.request_focus(filter_id));
        search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Space,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
        );
        assert!(search.agents_only);
    }

    #[test]
    fn agent_state_filter_shows_live_counts_and_marks_overflow() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let panel = rows().pop().unwrap();
        let mut rows: Vec<_> = (1..=10)
            .map(|pane| Row {
                target: Target::Pane { tab: 1, pane },
                agent_state: Some(AgentState::Working),
                ..panel.clone()
            })
            .collect();
        let mut search = SearchState {
            agents_only: true,
            open: true,
            query: "No match".into(),
            ..Default::default()
        };
        let filter_id = egui::Id::new(("outliner-agent-state-filter", "Working"));
        for (count, badge) in [(10, "+"), (9, "9"), (1, "1")] {
            rows.truncate(count);
            let (output, _, _) =
                search_frame(&context, &rows, &[1], &mut search, Default::default());
            let rect = context.read_response(filter_id).unwrap().rect;
            assert!(output.shapes.iter().any(|shape| matches!(
                &shape.shape, egui::Shape::Text(text)
                    if rect.contains(text.pos) && text.galley.text() == badge
            )));
            let label = format!("Working ({count})");
            let update = output.platform_output.accesskit_update.unwrap();
            assert!(
                update
                    .nodes
                    .iter()
                    .any(|(_, node)| node.label() == Some(label.as_str()))
            );
        }
    }

    #[test]
    fn agent_state_toggles_filter_live_results_and_combine_with_search() {
        let context = egui::Context::default();
        let mut rows = navigation_rows();
        rows[3].agent_state = Some(AgentState::Working);
        rows[4].agent_state = Some(AgentState::Error);
        rows[5].agent_state = Some(AgentState::Idle);
        let mut search = SearchState::default();
        let funnel = egui::Id::new("outliner-agent-filter");
        let widget = |context: &egui::Context, id| {
            context.viewport(|view| view.prev_pass.widgets.get(id).map(|widget| widget.rect))
        };
        let state_id =
            |state| egui::Id::new(("outliner-agent-state-filter", agent_state_label(state)));
        let state_button = |state| widget(&context, state_id(state));
        let click = |rows: &[Row], search: &mut SearchState, id| {
            search_click(
                &context,
                rows,
                search,
                widget(&context, id).unwrap().center(),
            );
            search_frame(&context, rows, &[], search, Default::default());
        };
        let visible = || {
            [3_u64, 4, 5].map(|pane| {
                widget(&context, egui::Id::new(("outliner-search-result", pane))).is_some()
            })
        };
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert!(state_button(AgentState::Working).is_none());
        click(&rows, &mut search, funnel);
        assert_eq!(visible(), [true, true, true]);
        for state in AGENT_STATES {
            assert_eq!(
                state_button(state).is_some(),
                rows.iter().any(|row| row.agent_state == Some(state))
            );
        }

        let narrow = Rect::from_min_size(Pos2::ZERO, Vec2::new(220.0, 120.0));
        let narrow_context = egui::Context::default();
        let mut narrow_rows = rows.clone();
        for state in [
            AgentState::NeedsInput,
            AgentState::Done,
            AgentState::Paused,
            AgentState::Unknown,
        ] {
            narrow_rows.push(Row {
                target: Target::Pane {
                    tab: 1,
                    pane: narrow_rows.len() as Id,
                },
                agent_state: Some(state),
                ..rows[3].clone()
            });
        }
        search_frame(
            &narrow_context,
            &narrow_rows,
            &[5],
            &mut search,
            egui::RawInput {
                screen_rect: Some(narrow),
                ..Default::default()
            },
        );
        let narrow_funnel = widget(&narrow_context, funnel).unwrap();
        assert!(narrow.contains_rect(narrow_funnel));
        for state in AGENT_STATES {
            let rect = widget(&narrow_context, state_id(state)).unwrap();
            assert!(
                narrow.contains_rect(rect)
                    && rect.left() >= narrow_funnel.right()
                    && rect.center().y == narrow_funnel.center().y,
                "{state:?} is outside the filter row: {rect:?}"
            );
        }
        click(&rows, &mut search, state_id(AgentState::Working));
        assert_eq!(visible(), [true, false, false]);
        click(&rows, &mut search, state_id(AgentState::Error));
        assert_eq!(visible(), [true, true, false]);

        rows[5].agent_state = Some(AgentState::Working);
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert_eq!(visible(), [true, true, true]);
        search.start();
        search.query = "Tracks".into();
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert_eq!(visible(), [false, false, true]);
        assert!(state_button(AgentState::Idle).is_none());
        assert!(state_button(AgentState::Error).is_some());
        search.close();

        click(&rows, &mut search, funnel);
        assert!(state_button(AgentState::Working).is_none());
        click(&rows, &mut search, funnel);
        click(&rows, &mut search, state_id(AgentState::Working));
        assert_eq!(visible(), [false, true, false]);
        context.memory_mut(|memory| memory.request_focus(state_id(AgentState::Error)));
        search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Space,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
        );
        assert_eq!(visible(), [true, true, true]);

        click(&rows, &mut search, state_id(AgentState::Error));
        rows[4].agent_state = Some(AgentState::Paused);
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert!(state_button(AgentState::Error).is_none());
        assert!(state_button(AgentState::Paused).is_some());
        assert_eq!(visible(), [true, true, true]);
    }

    #[test]
    fn agent_filter_hides_idle_quick_terminal_and_restores_it_when_working() {
        use crate::workspace::{Tab, WindowState, Workspace};

        let mut workspace = Workspace::default();
        for (id, tab, pane, quick) in [(1, 2, 3, false), (4, 5, 6, true)] {
            workspace.windows.push(WindowState {
                id,
                tabs: vec![Tab::new(tab, pane, "/tmp".into())],
                active_tab: 0,
                frame: [0.0; 4],
                quick,
            });
        }
        let mut rows = crate::outliner::workspace_rows(
            &workspace,
            Some(4),
            &[(3, "Regular".into()), (6, "Scratch".into())].into(),
            &Default::default(),
            &[4].into(),
            &Default::default(),
        );
        rows[1].agent_state = Some(AgentState::Idle);
        let context = egui::Context::default();
        let mut search = SearchState {
            open: true,
            ..Default::default()
        };
        for (agents_only, state, visible) in [
            (false, AgentState::Idle, true),
            (true, AgentState::Idle, false),
            (true, AgentState::Working, true),
            (true, AgentState::Idle, false),
            (false, AgentState::Idle, true),
        ] {
            rows[3].agent_state = Some(state);
            search.agents_only = agents_only;
            let (output, _, _) =
                search_frame(&context, &rows, &[6, 3], &mut search, Default::default());
            let widget = |id| {
                context.viewport(|view| view.prev_pass.widgets.get(id).map(|widget| widget.rect))
            };
            for id in ["outliner-search-result", "outliner-pin-number"] {
                assert!(widget(egui::Id::new((id, 3_u64))).is_some());
                assert_eq!(widget(egui::Id::new((id, 6_u64))).is_some(), visible);
            }
            if !visible {
                assert!(!output.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text) if text.galley.text() == "Scratch"
                )));
                let idle = widget(egui::Id::new(("outliner-agent-state-filter", "Idle")))
                    .expect("the regular idle pane still counts");
                assert!(output.shapes.iter().any(|shape| matches!(
                    &shape.shape, egui::Shape::Text(text)
                        if idle.contains(text.pos) && text.galley.text() == "1"
                )));
            }
        }
    }

    #[test]
    fn agent_filter_prioritizes_states_and_keeps_fuzzy_order_within_a_priority() {
        let context = egui::Context::default();
        let panel = rows().pop().unwrap();
        let rows = [
            (1, AgentState::Idle, "Panel"),
            (2, AgentState::Working, "Panel"),
            (3, AgentState::Error, "xPanel"),
            (4, AgentState::Done, "Panel"),
            (5, AgentState::NeedsInput, "Panel"),
            (6, AgentState::Paused, "Panel"),
            (7, AgentState::Unknown, "Panel"),
        ]
        .map(|(pane, state, label)| Row {
            target: Target::Pane { tab: 1, pane },
            label: label.into(),
            agent_state: Some(state),
            ..panel.clone()
        });
        let mut search = SearchState {
            agents_only: true,
            ..Default::default()
        };
        for (query, order) in [
            ("", [3, 5, 4, 2, 6, 7, 1]),
            ("panel", [5, 3, 4, 2, 6, 7, 1]),
        ] {
            search.open = !query.is_empty();
            search.query = query.into();
            search_frame(&context, &rows, &[], &mut search, Default::default());
            let positions = context.viewport(|view| {
                order.map(|pane: Id| {
                    view.prev_pass
                        .widgets
                        .get(egui::Id::new(("outliner-search-result", pane)))
                        .unwrap()
                        .rect
                        .top()
                })
            });
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "query {query:?}, expected pane order {order:?}, got row positions {positions:?}"
            );
        }
    }

    #[test]
    fn search_orders_branches_by_best_match_and_navigates_visible_panels() {
        let context = egui::Context::default();
        let mut rows = navigation_rows();
        rows[3].label = "Panel".into();
        rows[4].label = "xPanel".into();
        rows[5].label = "xxPanel".into();
        let other: Vec<_> = rows[..4]
            .iter()
            .map(|row| Row {
                target: match row.target {
                    Target::Window(_) => Target::Window(200),
                    Target::Tab(_) => Target::Tab(21),
                    Target::Quad { .. } => Target::Quad { tab: 21, node: 22 },
                    Target::Pane { .. } => Target::Pane { tab: 21, pane: 23 },
                },
                label: if matches!(row.target, Target::Pane { .. }) {
                    "Panel".into()
                } else {
                    row.label.clone()
                },
                focused: false,
                ancestor: false,
                ..row.clone()
            })
            .collect();
        rows.extend(other);
        let mut search = SearchState::default();
        search.start();
        search.query = "panel".into();
        for _ in 0..2 {
            search_frame(&context, &rows, &[], &mut search, Default::default());
        }
        let (output, _, _) = search_frame(&context, &rows, &[], &mut search, Default::default());
        assert_eq!(output.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Work")).count(), 2);
        let result = |pane| {
            context
                .read_response(egui::Id::new(("outliner-search-result", pane)))
                .unwrap()
                .rect
        };
        let rects = [3_u64, 4, 5, 23].map(result);
        assert!(
            rects
                .windows(2)
                .all(|pair| pair[0].bottom() < pair[1].top())
        );
        for pane in [3, 4, 5, 23, 3] {
            let (_, output, _) = search_frame(
                &context,
                &rows,
                &[],
                &mut search,
                egui::RawInput {
                    events: vec![control_key(egui::Key::N, false)],
                    ..Default::default()
                },
            );
            assert_eq!(
                output.preview,
                Some(Target::Pane {
                    tab: if pane == 23 { 21 } else { 1 },
                    pane
                })
            );
        }
        let disclosure = context
            .read_response(egui::Id::new(("outliner-disclosure", Target::Window(10))))
            .unwrap()
            .rect;
        assert_eq!(
            search_click(&context, &rows, &mut search, disclosure.center()).selected,
            None
        );
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert!(context.viewport(|view| {
            view.prev_pass
                .widgets
                .get(egui::Id::new(("outliner-search-result", 3_u64)))
                .is_none()
        }));
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![control_key(egui::Key::N, false)],
                ..Default::default()
            },
        );
        assert_eq!(output.preview, Some(Target::Pane { tab: 21, pane: 23 }));
        search_click(&context, &rows, &mut search, disclosure.center());
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert!(context.viewport(|view| {
            view.prev_pass
                .widgets
                .get(egui::Id::new(("outliner-search-result", 3_u64)))
                .is_some()
        }));
    }

    #[test]
    fn search_navigation_wraps_repeats_and_leaves_the_editor_focused() {
        let context = egui::Context::default();
        let rows = navigation_rows();
        let mut search = SearchState::default();
        search.start();
        assert_eq!(
            search_frame(&context, &rows, &[], &mut search, Default::default()).1,
            Output::default()
        );
        for (key, repeat, pane) in [
            (egui::Key::N, false, 3),
            (egui::Key::N, true, 4),
            (egui::Key::N, true, 5),
            (egui::Key::N, true, 3),
            (egui::Key::P, false, 5),
        ] {
            let (_, output, _) = search_frame(
                &context,
                &rows,
                &[],
                &mut search,
                egui::RawInput {
                    events: vec![control_key(key, repeat)],
                    ..Default::default()
                },
            );
            assert_eq!(
                output,
                Output {
                    preview: Some(Target::Pane { tab: 1, pane }),
                    ..Output::default()
                }
            );
            assert_eq!(search.selected_pane, Some(pane));
            assert!(search.query.is_empty());
            assert!(
                context.memory(|memory| memory.has_focus(egui::Id::new("outliner-search-query")))
            );
            assert_eq!(
                search_frame(&context, &rows, &[], &mut search, Default::default()).1,
                Output::default()
            );
        }
        search.close();
        search.start();
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![control_key(egui::Key::P, false)],
                ..Default::default()
            },
        );
        assert_eq!(
            output.preview,
            Some(rows[5].target),
            "previous from no selection starts at the end"
        );
    }

    #[test]
    fn search_acceptance_uses_same_frame_typing_and_navigation() {
        for (key, modifiers) in [
            (egui::Key::Enter, egui::Modifiers::NONE),
            (egui::Key::Escape, egui::Modifiers::NONE),
            (egui::Key::OpenBracket, egui::Modifiers::CTRL),
        ] {
            let context = egui::Context::default();
            let rows = navigation_rows();
            let mut search = SearchState::default();
            search.start();
            search_frame(&context, &rows, &[], &mut search, Default::default());
            let (_, output, _) = search_frame(
                &context,
                &rows,
                &[],
                &mut search,
                egui::RawInput {
                    events: vec![
                        egui::Event::Text("ts".into()),
                        control_key(egui::Key::N, false),
                        egui::Event::Key {
                            key,
                            physical_key: None,
                            pressed: true,
                            repeat: false,
                            modifiers,
                        },
                    ],
                    ..Default::default()
                },
            );
            assert_eq!(
                output,
                Output {
                    selected: Some(rows[3].target),
                    ..Output::default()
                }
            );
            assert!(!search.open);
        }
    }

    #[test]
    fn search_selection_survives_edits_and_reordering_but_clears_on_removal() {
        let context = egui::Context::default();
        let mut rows = navigation_rows();
        let mut search = SearchState::default();
        search.start();
        search_frame(&context, &rows, &[], &mut search, Default::default());
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![
                    egui::Event::Text("t".into()),
                    control_key(egui::Key::N, false),
                    control_key(egui::Key::N, false),
                ],
                ..Default::default()
            },
        );
        assert_eq!(output.preview, Some(rows[4].target));
        rows.swap(3, 4);
        assert_eq!(
            search_frame(&context, &rows, &[], &mut search, Default::default()).1,
            Output::default()
        );
        assert_eq!(search.selected_pane, Some(4));
        rows.swap(3, 4);
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![egui::Event::Text("s".into())],
                ..Default::default()
            },
        );
        assert_eq!(search.query, "ts");
        assert_eq!(output, Output::default());
        assert_eq!(search.selected_pane, Some(4));
        rows.remove(4);
        assert_eq!(
            search_frame(&context, &rows, &[], &mut search, Default::default()).1,
            Output::default()
        );
        assert_eq!(search.selected_pane, None);
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![control_key(egui::Key::P, false)],
                ..Default::default()
            },
        );
        assert_eq!(output.preview, Some(rows[4].target));
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![
                    egui::Event::Text("zzz".into()),
                    control_key(egui::Key::N, false),
                ],
                ..Default::default()
            },
        );
        assert_eq!(output, Output::default());
        assert_eq!(search.selected_pane, None);
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: (0..5)
                    .map(|_| egui::Event::Key {
                        key: egui::Key::Backspace,
                        physical_key: None,
                        pressed: true,
                        repeat: true,
                        modifiers: egui::Modifiers::NONE,
                    })
                    .collect(),
                ..Default::default()
            },
        );
        assert!(search.query.is_empty());
        assert_eq!(output, Output::default());
        assert_eq!(search.selected_pane, None);
    }

    #[test]
    fn search_accepts_the_clicked_result_without_resetting_to_first() {
        let context = egui::Context::default();
        let rows = navigation_rows();
        let mut search = SearchState::default();
        search.start();
        search.query = "ts".into();
        for _ in 0..2 {
            search_frame(&context, &rows, &[], &mut search, Default::default());
        }
        let result = context
            .read_response(egui::Id::new(("outliner-search-result", 4_u64)))
            .unwrap()
            .rect;
        assert_eq!(
            search_click(&context, &rows, &mut search, result.center()).selected,
            Some(rows[4].target)
        );
        assert_eq!(search.selected_pane, Some(4));
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::NONE,
                }],
                ..Default::default()
            },
        );
        assert_eq!(
            output,
            Output {
                selected: Some(rows[4].target),
                hovered: Some(rows[4].target),
                ..Output::default()
            }
        );
        assert!(!search.open);
    }

    #[test]
    fn search_navigation_reveals_selected_result_without_resetting_manual_scroll() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let template = rows().pop().unwrap();
        let rows: Vec<_> = (0..30)
            .map(|pane| Row {
                target: Target::Pane { tab: 1, pane },
                label: format!("Panel {pane}"),
                depth: 0,
                focused: pane == 0,
                ..template.clone()
            })
            .collect();
        let mut search = SearchState::default();
        search.start();
        search.query = "p".into();
        let (_, _, scroll_id) = search_frame(&context, &rows, &[], &mut search, Default::default());
        search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![control_key(egui::Key::N, false)],
                ..Default::default()
            },
        );
        let mut state = egui::scroll_area::State::load(&context, scroll_id).unwrap();
        state.offset.y = 96.0;
        state.store(&context, scroll_id);
        assert_eq!(
            search_frame(&context, &rows, &[], &mut search, Default::default()).1,
            Output::default()
        );
        assert_eq!(
            egui::scroll_area::State::load(&context, scroll_id)
                .unwrap()
                .offset
                .y,
            96.0
        );
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![egui::Event::Text("a".into())],
                ..Default::default()
            },
        );
        assert_eq!(
            output,
            Output::default(),
            "refining the same selected panel does not preview again"
        );
        assert_eq!(
            egui::scroll_area::State::load(&context, scroll_id)
                .unwrap()
                .offset
                .y,
            0.0,
            "an explicit query edit reveals the selected result even when its ID is unchanged"
        );
        let mut state = egui::scroll_area::State::load(&context, scroll_id).unwrap();
        state.offset.y = 96.0;
        state.store(&context, scroll_id);
        search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![control_key(egui::Key::N, false)],
                ..Default::default()
            },
        );
        let offset = egui::scroll_area::State::load(&context, scroll_id)
            .unwrap()
            .offset
            .y;
        assert!(
            offset > 0.0 && offset < 96.0,
            "only reveal the selected row above the viewport"
        );
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: (0..20).map(|_| control_key(egui::Key::N, true)).collect(),
                ..Default::default()
            },
        );
        assert_eq!(output.preview, Some(rows[21].target));
        let (output, result, _) =
            search_frame(&context, &rows, &[], &mut search, Default::default());
        assert_eq!(result, Output::default());
        let selected = node(&output, "Search result: Panel 21").unwrap();
        assert_eq!(selected.toggled(), Some(egui::accesskit::Toggled::True));
        let bounds = selected.bounds().unwrap();
        assert!(bounds.y0 >= 8.0 && bounds.y1 <= 374.0, "{bounds:?}");
        assert!(
            egui::scroll_area::State::load(&context, scroll_id)
                .unwrap()
                .offset
                .y
                > 96.0
        );
        assert_eq!(search.query, "pa");
    }

    #[test]
    fn outliner_styles_each_dotted_suffix_and_keeps_search_highlights() {
        let font = FontId::proportional(13.0);
        let weight = egui::epaint::text::VariationCoords::new([("wght", 700.0)]);
        let label = "WebKit, git-million.git.git-million-status-testing, gitoxide.fsmonitor-support, .config, rust, ends.";
        let context = egui::Context::default();
        context.set_theme(egui::Theme::Dark);
        let mut rows = rows();
        rows[2].label = label.into();
        rows[2].color = Some([64, 216, 112]);
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        let text = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == label => Some(text),
                _ => None,
            })
            .expect("collapsed quad label");
        let foreground = text.galley.job.sections[0].format.color;
        let bold: Vec<_> = text
            .galley
            .job
            .sections
            .iter()
            .filter_map(|section| {
                let bold = section.format.coords == weight;
                assert_eq!(
                    section.format.color,
                    if bold { rgb([64, 216, 112]) } else { foreground }
                );
                bold.then(|| &label[section.byte_range.start.0..section.byte_range.end.0])
            })
            .collect();
        assert_eq!(bold, ["git-million-status-testing", "fsmonitor-support"]);

        let label = "src.ßeta";
        let job = label_job(
            label,
            font.clone(),
            Color32::WHITE,
            std::slice::from_ref(&(2..6)),
            Some((
                &font,
                Some(LabelBackground {
                    fill: Color32::BLACK,
                    accent: Color32::GREEN,
                }),
            )),
        );
        let styles: Vec<_> = job
            .sections
            .iter()
            .map(|section| {
                (
                    &label[section.byte_range.start.0..section.byte_range.end.0],
                    section.format.coords == weight,
                    section.format.underline != Stroke::NONE,
                )
            })
            .collect();
        assert_eq!(
            styles,
            [
                ("sr", false, false),
                ("c.", false, true),
                ("ß", true, true),
                ("eta", true, false),
            ]
        );
    }

    #[test]
    fn suffix_text_uses_the_accent_when_it_contrasts_with_the_row() {
        for r in (0..=255).step_by(17) {
            for g in (0..=255).step_by(17) {
                for b in (0..=255).step_by(17) {
                    let accent = Color32::from_rgb(r, g, b);
                    for fill in [accent, Color32::BLACK, Color32::WHITE] {
                        let surface = LabelBackground { fill, accent };
                        for search_fill in [
                            Color32::TRANSPARENT,
                            Color32::WHITE.gamma_multiply(0.15),
                            Color32::BLACK.gamma_multiply(0.15),
                        ] {
                            let background = fill.blend(search_fill);
                            let text = surface.suffix_color(search_fill);
                            assert!(
                                contrast(text, background) >= 4.5,
                                "accent {accent:?}, background {background:?}, text {text:?}"
                            );
                            if contrast(accent, background) >= 4.5 {
                                assert_eq!(text, accent);
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn search_typing_highlights_only_matching_panel_characters() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        rows[2].label = rows[3].label.clone();
        let mut search = SearchState::default();
        search.start();
        search_frame(&context, &rows, &[3], &mut search, Default::default());
        let (output, result, _) = search_frame(
            &context,
            &rows,
            &[3],
            &mut search,
            egui::RawInput {
                events: vec![egui::Event::Text("tst".into())],
                ..Default::default()
            },
        );
        assert_eq!(search.query, "tst");
        assert_eq!(result, Output::default());
        assert_eq!(search.selected_pane, None);
        assert!(node(&output, "Search result: Tests").is_some());
        assert!(node(&output, "Unpin panel: Tests").is_some());
        assert_eq!(
            output
                .shapes
                .iter()
                .filter(|shape| {
                    matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Tests")
                })
                .count(),
            2,
            "pin and search result each draw the name once"
        );
        let mut matched = Vec::new();
        for shape in &output.shapes {
            let egui::Shape::Text(text) = &shape.shape else {
                continue;
            };
            for section in &text.galley.job.sections {
                if section.format.underline != Stroke::NONE {
                    assert_eq!(text.galley.job.text, "Tests");
                    assert_eq!(section.format.underline.color, section.format.color);
                    assert_ne!(section.format.color, rgb([210, 110, 70]));
                    assert_eq!(
                        section.format.background,
                        section.format.color.gamma_multiply(0.15)
                    );
                    matched.push(
                        text.galley.job.text[section.byte_range.start.0..section.byte_range.end.0]
                            .to_owned(),
                    );
                }
            }
        }
        assert_eq!(matched, ["T", "st"]);
    }

    #[test]
    fn filtered_rows_highlight_the_focused_panel_or_quad() {
        let context = egui::Context::default();
        let visuals = egui::Visuals::dark();
        let neutral = visuals.text_color();
        context.set_visuals(visuals);
        let mut rows = navigation_rows();
        rows[3].agent_state = Some(AgentState::Working);
        let mut search = SearchState {
            agents_only: true,
            ..Default::default()
        };
        let accent = TabAccent::new(rows[3].color, [210, 110, 70]);
        for (panel_focused, quad_focused) in [(true, true), (false, true), (false, false)] {
            rows[2].ancestor = quad_focused;
            rows[3].focused = panel_focused;
            rows[4].focused = quad_focused && !panel_focused;
            let (output, _, _) =
                search_frame(&context, &rows, &[], &mut search, Default::default());
            assert!(
                context
                    .read_response(egui::Id::new(("outliner-search-result", 4_u64)))
                    .is_none()
            );
            let row_rect = context
                .read_response(egui::Id::new(("outliner-search-result", 3_u64)))
                .unwrap()
                .rect;
            let highlight = output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect)
                    if rect.fill == rgb(accent.background) && rect.rect.min == row_rect.min =>
                {
                    Some(rect.rect)
                }
                _ => None,
            });
            let (text, panel_crumb) = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Tests" => {
                        Some((text, shape.clip_rect))
                    }
                    _ => None,
                })
                .unwrap();
            let expected = if panel_focused {
                Some(row_rect)
            } else if quad_focused {
                Some(Rect::from_min_max(
                    row_rect.min,
                    Pos2::new(panel_crumb.left() - 12.0, row_rect.bottom()),
                ))
            } else {
                None
            };
            assert_eq!(highlight, expected);
            let color = if panel_focused {
                rgb(accent.foreground)
            } else {
                neutral
            };
            assert_eq!(text.galley.job.sections[0].format.color, color);
        }
    }

    #[test]
    fn filtered_outliner_shows_unrepresented_focus_above_pins() {
        let mut rows = navigation_rows();
        rows[5].depth = rows[2].depth;
        rows[3].agent_state = Some(AgentState::Idle);
        rows[5].agent_state = Some(AgentState::Working);
        let accent = TabAccent::new(rows[3].color, [210, 110, 70]);
        for (query, agents_only, pins, extra_row, name_count) in [
            ("Tracks", false, &[5][..], true, 1),
            ("", true, &[5], true, 1),
            ("Missing", false, &[], true, 1),
            ("tsts", false, &[5], false, 1),
            ("Tasks", false, &[5], false, 0),
            ("Missing", false, &[3], false, 1),
            ("Missing", false, &[4], false, 0),
        ] {
            let context = egui::Context::default();
            let mut search = SearchState {
                open: !agents_only,
                agents_only,
                query: query.into(),
                agent_states: vec![AgentState::Working],
                ..Default::default()
            };
            let (output, interaction, _) =
                search_frame(&context, &rows, pins, &mut search, Default::default());
            assert_eq!(interaction, Output::default());
            let names_drawn: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == "Tests" => Some(text),
                    _ => None,
                })
                .collect();
            assert_eq!(
                names_drawn.len(),
                name_count,
                "query {query:?}, pins {pins:?}"
            );
            if extra_row {
                let label_rect = names_drawn[0].visual_bounding_rect();
                let focus = output.shapes.iter().find_map(|shape| match &shape.shape {
                    egui::Shape::Rect(rect)
                        if rect.fill == rgb(accent.background)
                            && rect.rect.contains_rect(label_rect) =>
                    {
                        Some(rect.rect)
                    }
                    _ => None,
                });
                let focus = focus.expect("the extra row uses the focus accent");
                for id in ["outliner-pin-number", "outliner-pin"] {
                    assert!(context.read_response(egui::Id::new((id, 3_u64))).is_none());
                }
                if let Some(pin) =
                    context.read_response(egui::Id::new(("outliner-pin-number", 5_u64)))
                {
                    assert!(focus.bottom() < pin.rect.top());
                }
            }
        }
    }

    #[test]
    fn filtered_focus_label_fits_above_the_search_field_at_minimum_size() {
        let context = egui::Context::default();
        let panel = rows().pop().unwrap();
        let mut rows = vec![panel.clone()];
        for (index, state) in AGENT_STATES.into_iter().enumerate() {
            rows.push(Row {
                target: Target::Pane {
                    tab: 1,
                    pane: index as Id + 4,
                },
                label: format!("Agent {index}"),
                focused: false,
                agent_state: Some(state),
                ..panel.clone()
            });
        }
        let mut search = SearchState {
            open: true,
            agents_only: true,
            query: "Missing".into(),
            ..Default::default()
        };
        let (output, _, _) = search_frame(
            &context,
            &rows,
            &[4],
            &mut search,
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(220.0, 120.0))),
                ..Default::default()
            },
        );
        assert!(output.shapes.iter().any(|shape| matches!(
            &shape.shape, egui::Shape::Text(text)
                if text.galley.text() == "Tests" && shape.clip_rect.contains_rect(text.visual_bounding_rect())
        )));
    }

    #[test]
    fn search_accept_keys_without_navigation_close_without_selecting() {
        for (key, modifiers) in [
            (egui::Key::Enter, egui::Modifiers::NONE),
            (egui::Key::Escape, egui::Modifiers::NONE),
            (egui::Key::OpenBracket, egui::Modifiers::CTRL),
        ] {
            for query in ["", "bld", "missing"] {
                let context = egui::Context::default();
                let mut rows = rows();
                rows.push(Row {
                    target: Target::Pane { tab: 1, pane: 4 },
                    label: "Build artifacts".into(),
                    focused: false,
                    ..rows.last().unwrap().clone()
                });
                rows.push(Row {
                    target: Target::Pane { tab: 1, pane: 5 },
                    label: "Build".into(),
                    ..rows.last().unwrap().clone()
                });
                let mut search = SearchState::default();
                search.start();
                search_frame(&context, &rows, &[], &mut search, Default::default());
                let (_, result, _) = search_frame(
                    &context,
                    &rows,
                    &[],
                    &mut search,
                    egui::RawInput {
                        events: vec![
                            egui::Event::Text(query.into()),
                            egui::Event::ModifiersChanged(modifiers),
                            egui::Event::Key {
                                key,
                                physical_key: None,
                                pressed: true,
                                repeat: false,
                                modifiers,
                            },
                        ],
                        ..Default::default()
                    },
                );
                assert_eq!(
                    result.selected, None,
                    "{key:?} must close without selecting for {query:?}"
                );
                assert!(!search.open);
                assert!(search.query.is_empty());
            }
        }
    }

    #[test]
    fn search_result_ancestor_click_selects_panel_and_can_resume_typing() {
        let context = egui::Context::default();
        let rows = rows();
        let mut search = SearchState::default();
        search.start();
        search.query = "ts".into();
        for _ in 0..2 {
            search_frame(&context, &rows, &[], &mut search, Default::default());
        }
        let result = context
            .read_response(egui::Id::new(("outliner-search-result", 3_u64)))
            .unwrap()
            .rect;
        let selected = search_click(
            &context,
            &rows,
            &mut search,
            result.left_center() + Vec2::new(10.0, 0.0),
        );
        assert_eq!(selected.selected, Some(rows[3].target));
        assert!(search.open);
        assert_eq!(search.query, "ts");
        search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                focused: false,
                events: vec![egui::Event::WindowFocused(false)],
                ..Default::default()
            },
        );
        search.focus();
        search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![
                    egui::Event::WindowFocused(true),
                    egui::Event::Text("t".into()),
                ],
                ..Default::default()
            },
        );
        assert_eq!(search.query, "tst");
        let close = context
            .read_response(egui::Id::new("outliner-search-close"))
            .unwrap()
            .rect;
        assert_eq!(
            search_click(&context, &rows, &mut search, close.center()),
            Output::default()
        );
        assert!(!search.open);
    }

    #[test]
    fn search_footer_stays_below_pins_and_results_in_a_narrow_panel() {
        for size in [Vec2::new(400.0, 420.0), Vec2::new(180.0, 240.0)] {
            let context = egui::Context::default();
            context.enable_accesskit();
            let rows = rows();
            let mut search = SearchState::default();
            search.start();
            search.query = "tst".into();
            for _ in 0..2 {
                search_frame(
                    &context,
                    &rows,
                    &[3],
                    &mut search,
                    egui::RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        ..Default::default()
                    },
                );
            }
            let response = |id| context.read_response(id).unwrap().rect;
            let field = response(egui::Id::new("outliner-search-query"));
            let close = response(egui::Id::new("outliner-search-close"));
            let result = response(egui::Id::new(("outliner-search-result", 3_u64)));
            let pin = response(egui::Id::new(("outliner-pin", 3_u64)));
            assert!(field.left() >= 0.0 && field.right() < close.left());
            assert!(close.right() <= size.x && close.bottom() <= size.y);
            assert!(
                size.y - close.bottom() <= 10.0,
                "footer stays at the bottom"
            );
            assert!(pin.bottom() < result.top() && result.bottom() < field.top());
            assert!(result.right() <= size.x);
        }
    }

    #[test]
    fn search_preserves_tree_scroll_until_focus_changes_then_reveals_the_new_panel() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let template = rows().pop().unwrap();
        let mut rows: Vec<_> = (0..30)
            .map(|index| Row {
                target: Target::Pane {
                    tab: 1,
                    pane: index,
                },
                label: format!("Panel {index}"),
                focused: index == 0,
                depth: 0,
                ..template.clone()
            })
            .collect();
        let mut search = SearchState::default();
        let (_, _, scroll_id) = search_frame(&context, &rows, &[], &mut search, Default::default());
        let mut scroll = egui::scroll_area::State::load(&context, scroll_id).unwrap();
        scroll.offset.y = 96.0;
        scroll.store(&context, scroll_id);
        search.start();
        search.query = "panel 29".into();
        search_frame(&context, &rows, &[], &mut search, Default::default());
        search.close();
        search_frame(&context, &rows, &[], &mut search, Default::default());
        assert_eq!(
            egui::scroll_area::State::load(&context, scroll_id)
                .unwrap()
                .offset
                .y,
            96.0
        );
        search.start();
        search.query = "panel 29".into();
        rows[0].focused = false;
        rows[29].focused = true;
        search_frame(&context, &rows, &[], &mut search, Default::default());
        search.close();
        search_frame(&context, &rows, &[], &mut search, Default::default());
        let (output, _, _) = search_frame(&context, &rows, &[], &mut search, Default::default());
        let pane = bounds(&output, &rows[29]);
        assert!(pane.top() >= 8.0 && pane.bottom() <= 412.0, "{pane:?}");
    }

    #[test]
    fn search_footer_clips_empty_and_filtered_results_even_at_minimum_window_height() {
        let template = rows().pop().unwrap();
        let rows: Vec<_> = (0..30)
            .map(|index| Row {
                target: Target::Pane {
                    tab: 1,
                    pane: index,
                },
                label: format!("Panel {index}"),
                depth: 0,
                focused: index == 0,
                ..template.clone()
            })
            .collect();
        for size in [Vec2::new(400.0, 420.0), Vec2::new(220.0, 120.0)] {
            for query in ["", "panel"] {
                let context = egui::Context::default();
                let mut search = SearchState::default();
                search.start();
                search.query = query.into();
                for _ in 0..3 {
                    search_frame(
                        &context,
                        &rows,
                        &[0],
                        &mut search,
                        egui::RawInput {
                            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                            ..Default::default()
                        },
                    );
                }
                let field = context
                    .read_response(egui::Id::new("outliner-search-query"))
                    .unwrap()
                    .rect;
                for row in &rows {
                    let Target::Pane { pane, .. } = row.target else {
                        unreachable!()
                    };
                    let id = egui::Id::new(("outliner-search-result", pane));
                    let rect = context.read_response(id).unwrap().interact_rect;
                    if rect.is_positive() {
                        assert!(
                            rect.bottom() < field.top(),
                            "{size:?}: {rect:?} overlaps {field:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pinned_highlight_follows_focus_with_readable_accent_colors() {
        let mut rows = rows();
        rows[3].color = Some([40, 70, 110]);
        for (pane, label) in [(4, "Build"), (5, "Unpinned")] {
            rows.push(Row {
                target: Target::Pane { tab: 1, pane },
                label: label.into(),
                color: None,
                ..rows[3].clone()
            });
        }
        for visuals in [egui::Visuals::dark(), egui::Visuals::light()] {
            let context = egui::Context::default();
            context.set_visuals(visuals);
            context.enable_accesskit();
            for focused in [Some(3), Some(4), Some(5), None] {
                for row in &mut rows {
                    row.focused =
                        matches!(row.target, Target::Pane { pane, .. } if Some(pane) == focused);
                }
                pin_frame(&context, &rows, &[3, 4], Vec::new());
                let (output, _) = pin_frame(&context, &rows, &[3, 4], Vec::new());
                for (index, pane) in [(3, 3), (4, 4)] {
                    let handle = context
                        .read_response(egui::Id::new(("outliner-pin", pane as Id)))
                        .unwrap()
                        .rect;
                    let row = &rows[index];
                    let accent = TabAccent::new(row.color, [210, 110, 70]);
                    let pin_rect = context
                        .read_response(egui::Id::new(("outliner-pin-drop", pane as Id)))
                        .unwrap()
                        .rect;
                    let highlighted = output.shapes.iter().any(|shape| {
                        matches!(&shape.shape, egui::Shape::Rect(rect)
                            if rect.rect.contains_rect(pin_rect) && rect.fill == rgb(accent.background))
                    });
                    assert_eq!(highlighted, row.focused, "pin {pane}, focus {focused:?}");
                    if row.focused {
                        let text = output
                            .shapes
                            .iter()
                            .find_map(|shape| match &shape.shape {
                                egui::Shape::Text(text)
                                    if text.galley.text() == row.label
                                        && (text.pos.y - handle.center().y).abs()
                                            < ROW_HEIGHT / 2.0 =>
                                {
                                    Some(text)
                                }
                                _ => None,
                            })
                            .unwrap();
                        assert!(
                            text.galley
                                .job
                                .sections
                                .iter()
                                .all(|section| { section.format.color == rgb(accent.foreground) })
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pinned_quad_highlight_stops_before_the_panel_and_follows_its_current_quad() {
        use crate::workspace::{Tab, WindowState, Workspace};
        use rustty::config::Direction;
        let mut tab = Tab::new(1, 2, "/tmp".into());
        tab.split(3, 4, Direction::Right, "/tmp".into());
        tab.split(5, 6, Direction::Down, "/tmp".into());
        tab.focus(2);
        tab.split(7, 8, Direction::Down, "/tmp".into());
        tab.focus(2);
        tab.split(9, 10, Direction::Right, "/tmp".into());
        let mut changed = tab.clone();
        changed.close(9);
        let mut flat = Tab::new(1, 2, "/tmp".into());
        flat.split(3, 4, Direction::Right, "/tmp".into());
        let labels = [(2, "Pinned".into())].into();
        for visuals in [egui::Visuals::dark(), egui::Visuals::light()] {
            let context = egui::Context::default();
            let neutral = visuals.text_color();
            context.set_visuals(visuals);
            context.enable_accesskit();
            for tab in [tab.clone(), changed.clone(), flat.clone()] {
                let focuses: Vec<_> = [2, 9, 7, 3, 2]
                    .into_iter()
                    .filter(|pane| tab.contains(*pane))
                    .collect();
                let mut workspace = Workspace::default();
                workspace.windows.push(WindowState {
                    id: 100,
                    tabs: vec![tab],
                    active_tab: 0,
                    frame: [0.0; 4],
                    quick: false,
                });
                for focused in focuses {
                    workspace.windows[0].tabs[0].focus(focused);
                    let rows = crate::outliner::workspace_rows(
                        &workspace,
                        Some(100),
                        &labels,
                        &Default::default(),
                        &Default::default(),
                        &Default::default(),
                    );
                    let path = &pinned_paths(&rows, &[2])[0];
                    let quad = path
                        .iter()
                        .find(|row| matches!(row.target, Target::Quad { .. }));
                    pin_frame(&context, &rows, &[2], Vec::new());
                    let (output, _) = pin_frame(&context, &rows, &[2], Vec::new());
                    let handle = context
                        .read_response(egui::Id::new(("outliner-pin", 2_u64)))
                        .unwrap()
                        .rect;
                    let highlight = output.shapes.iter().find_map(|shape| match &shape.shape {
                        egui::Shape::Rect(rect)
                            if rect.rect.contains_rect(handle)
                                && rect.fill == rgb([210, 110, 70]) =>
                        {
                            Some(rect)
                        }
                        _ => None,
                    });
                    let panel = path.last().unwrap();
                    let pin_bounds = |row: &Row| {
                        let bounds = output
                            .platform_output
                            .accesskit_update
                            .as_ref()
                            .unwrap()
                            .nodes
                            .iter()
                            .filter_map(|(_, node)| {
                                (node.label() == Some(description(row).as_str()))
                                    .then(|| node.bounds())
                                    .flatten()
                            })
                            .find(|bounds| {
                                bounds.y0 < handle.bottom() as f64
                                    && bounds.y1 > handle.top() as f64
                            })
                            .unwrap();
                        Rect::from_min_max(
                            Pos2::new(bounds.x0 as f32, bounds.y0 as f32),
                            Pos2::new(bounds.x1 as f32, bounds.y1 as f32),
                        )
                    };
                    assert_eq!(
                        highlight.is_some(),
                        panel.focused || quad.is_some_and(|quad| quad.ancestor)
                    );
                    if let Some(quad) = quad.filter(|quad| quad.ancestor && !panel.focused) {
                        let highlight = highlight.unwrap();
                        assert_eq!(highlight.rect.right(), pin_bounds(quad).right());
                        assert!(highlight.rect.right() < pin_bounds(panel).left());
                        let text = output
                            .shapes
                            .iter()
                            .find_map(|shape| match &shape.shape {
                                egui::Shape::Text(text)
                                    if text.galley.text() == "Pinned"
                                        && (text.pos.y - handle.center().y).abs()
                                            < ROW_HEIGHT / 2.0 =>
                                {
                                    Some(text)
                                }
                                _ => None,
                            })
                            .unwrap();
                        assert!(
                            text.galley
                                .job
                                .sections
                                .iter()
                                .all(|section| section.format.color == neutral)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pinned_labels_skip_windows_and_stay_stable_when_switching_tabs() {
        use crate::workspace::{Tab, WindowState, Workspace};
        let mut workspace = Workspace::default();
        let mut window = WindowState {
            id: 100,
            tabs: vec![Tab::new(1, 2, "/tmp".into()), Tab::new(3, 4, "/tmp".into())],
            active_tab: 0,
            frame: [0.0; 4],
            quick: false,
        };
        window.tabs[0].title = Some("agents".into());
        window.tabs[1].title = Some("misc".into());
        workspace.windows = vec![
            window.clone(),
            WindowState {
                id: 200,
                tabs: vec![Tab::new(21, 22, "/tmp".into())],
                ..window
            },
        ];
        let labels = [
            (2, "gitoxide.check".into()),
            (4, "ghostty".into()),
            (22, "remote".into()),
        ]
        .into();
        let context = egui::Context::default();
        context.enable_accesskit();
        for active_tab in [0, 1, 0] {
            workspace.windows[0].active_tab = active_tab;
            let rows = crate::outliner::workspace_rows(
                &workspace,
                Some(100),
                &labels,
                &Default::default(),
                &Default::default(),
                &Default::default(),
            );
            let paths = pinned_paths(&rows, &[2, 4, 22]);
            assert!(
                paths
                    .iter()
                    .all(|path| matches!(path[0].target, Target::Window(_)))
            );
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(500.0, 500.0))),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        pins(
                            ui,
                            &paths,
                            &[2, 4, 22],
                            [210, 110, 70],
                            &panel_status_groups(&rows),
                        );
                    });
                },
            );
            output.textures_delta.clear();
            let text: Vec<_> = output
                .shapes
                .iter()
                .filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() != "›" => {
                        Some(text.galley.text())
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                text,
                [
                    "1",
                    "agents",
                    "gitoxide.check",
                    "2",
                    "misc",
                    "ghostty",
                    "3",
                    "remote"
                ]
            );
            let nodes = &output
                .platform_output
                .accesskit_update
                .as_ref()
                .unwrap()
                .nodes;
            assert!(!nodes.iter().any(|(_, node)| {
                node.label()
                    .is_some_and(|label| label.starts_with("Window:"))
            }));
            for path in &paths {
                for row in &path[1..] {
                    assert!(
                        node(&output, &description(row))
                            .unwrap()
                            .supports_action(egui::accesskit::Action::Click)
                    );
                }
            }
        }
    }

    #[test]
    fn pin_numbers_follow_pin_order_after_reordering_unpinning_and_hidden_paths() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        rows.push(Row {
            target: Target::Pane { tab: 1, pane: 4 },
            label: "Build".into(),
            focused: false,
            ..rows.last().unwrap().clone()
        });
        for pins in [
            &[3, 4][..],
            &[4, 3],
            &[3],
            &[99, 3, 4],
            &[10, 11, 12, 13, 14, 15, 16, 17, 18, 3, 4],
        ] {
            pin_frame(&context, &rows, pins, Vec::new());
            let (output, _) = pin_frame(&context, &rows, pins, Vec::new());
            for (index, pane) in pins
                .iter()
                .enumerate()
                .filter(|(_, pane)| matches!(pane, 3 | 4))
            {
                let number = (index + 1).to_string();
                let handle = context
                    .read_response(egui::Id::new(("outliner-pin", pane)))
                    .unwrap()
                    .rect;
                let text = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == number => Some(text),
                        _ => None,
                    })
                    .unwrap();
                assert!(text.pos.x + text.galley.size().x < handle.left());
                assert!((text.pos.y + text.galley.size().y / 2.0 - handle.center().y).abs() < 1.0);
                let label = if *pane == 3 { "Tests" } else { "Build" };
                assert_eq!(
                    node(&output, &format!("Unpin panel: {label}"))
                        .unwrap()
                        .description(),
                    Some(format!("Pin {number}").as_str()),
                );
            }
        }
    }

    #[test]
    fn pinned_breadcrumbs_navigate_and_drag_reorders_without_selecting_a_panel() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        rows.push(Row {
            target: Target::Pane { tab: 1, pane: 4 },
            label: "Build".into(),
            focused: false,
            ..rows.last().unwrap().clone()
        });
        let pins = [3, 4];
        pin_frame(&context, &rows, &pins, Vec::new());
        let (output, _) = pin_frame(&context, &rows, &pins, Vec::new());
        let ancestors: Vec<_> = output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .filter(|(_, node)| node.label() == Some(description(&rows[1]).as_str()))
            .collect();
        assert_eq!(
            ancestors.len(),
            3,
            "each pinned path and the tree expose their own ancestor control"
        );
        assert_ne!(ancestors[0].0, ancestors[1].0);
        let ancestor = ancestors[0].1.bounds().unwrap();
        let point = Pos2::new(
            (ancestor.x0 + ancestor.x1) as f32 / 2.0,
            (ancestor.y0 + ancestor.y1) as f32 / 2.0,
        );
        pin_frame(
            &context,
            &rows,
            &pins,
            vec![egui::Event::PointerMoved(point)],
        );
        let mut selected = None;
        for pressed in [true, false] {
            let (_, output) = pin_frame(
                &context,
                &rows,
                &pins,
                vec![egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            assert_eq!(output.reorder, None);
            selected = output.selected.or(selected);
        }
        assert_eq!(selected, Some(rows[1].target));

        let pin = context
            .read_response(egui::Id::new(("outliner-pin", 4_u64)))
            .unwrap()
            .rect
            .center();
        let to = context
            .read_response(egui::Id::new(("outliner-pin-drop", 3_u64)))
            .unwrap()
            .rect
            .center_top()
            + Vec2::new(0.0, 2.0);
        let (output, _) = pin_frame(&context, &rows, &pins, vec![egui::Event::PointerMoved(pin)]);
        assert_eq!(
            output.platform_output.cursor_icon,
            egui::CursorIcon::PointingHand
        );
        for pressed in [true, false] {
            let (_, output) = pin_frame(
                &context,
                &rows,
                &pins,
                vec![egui::Event::PointerButton {
                    pos: pin,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }],
            );
            assert_eq!(
                output,
                Output {
                    unpin: (!pressed).then_some(4),
                    ..Output::default()
                }
            );
        }
        for event in [
            egui::Event::PointerButton {
                pos: pin,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerMoved(to),
            egui::Event::PointerMoved(to),
            egui::Event::PointerButton {
                pos: to,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ] {
            assert_eq!(
                pin_frame(&context, &rows, &pins, vec![event]).1,
                Output::default()
            );
            assert!(!egui::DragAndDrop::has_payload_of_type::<Id>(&context));
        }
        let from = context
            .read_response(egui::Id::new(("outliner-pin-number", 4_u64)))
            .unwrap()
            .rect
            .center();
        assert!(from.x < pin.x);
        let (output, _) = pin_frame(
            &context,
            &rows,
            &pins,
            vec![egui::Event::PointerMoved(from)],
        );
        assert_eq!(output.platform_output.cursor_icon, egui::CursorIcon::Grab);
        for pressed in [true, false] {
            assert_eq!(
                pin_frame(
                    &context,
                    &rows,
                    &pins,
                    vec![egui::Event::PointerButton {
                        pos: from,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                )
                .1,
                Output::default()
            );
        }
        for event in [
            egui::Event::PointerMoved(from),
            egui::Event::PointerButton {
                pos: from,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
            egui::Event::PointerMoved(to),
            egui::Event::PointerMoved(to),
        ] {
            assert_eq!(
                pin_frame(&context, &rows, &pins, vec![event]).1,
                Output::default()
            );
        }
        assert!(egui::DragAndDrop::has_payload_of_type::<Id>(&context));
        let (output, _) = pin_frame(&context, &rows, &pins, Vec::new());
        assert_eq!(
            output.platform_output.cursor_icon,
            egui::CursorIcon::Grabbing
        );
        let (_, output) = pin_frame(
            &context,
            &rows,
            &pins,
            vec![egui::Event::PointerButton {
                pos: to,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            }],
        );
        assert_eq!(
            output,
            Output {
                selected: None,
                preview: None,
                hovered: None,
                reorder: Some((4, Some(3))),
                unpin: None,
            }
        );

        let id = egui::Id::new(("outliner-pin-number", 3_u64));
        let (output, _) = pin_frame(&context, &rows, &pins, Vec::new());
        let node_id = output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Reorder pinned panel: Tests"))
            .map(|(id, node)| {
                assert!(node.supports_action(egui::accesskit::Action::Increment));
                *id
            })
            .unwrap();
        let (_, output) = pin_frame(
            &context,
            &rows,
            &pins,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Increment,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: node_id,
                    data: None,
                },
            )],
        );
        assert_eq!(
            output,
            Output {
                selected: None,
                preview: None,
                hovered: None,
                reorder: Some((3, None)),
                unpin: None,
            }
        );
        context.memory_mut(|memory| memory.request_focus(id));
        let (_, output) = pin_frame(
            &context,
            &rows,
            &pins,
            vec![egui::Event::Key {
                key: egui::Key::ArrowDown,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::ALT,
            }],
        );
        assert_eq!(
            output,
            Output {
                selected: None,
                preview: None,
                hovered: None,
                reorder: Some((3, None)),
                unpin: None,
            }
        );
        let (output, _) = pin_frame(&context, &rows, &pins, Vec::new());
        let node_id = output
            .platform_output
            .accesskit_update
            .as_ref()
            .unwrap()
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Unpin panel: Tests"))
            .map(|(id, node)| {
                assert!(!node.supports_action(egui::accesskit::Action::Increment));
                *id
            })
            .unwrap();
        let (_, output) = pin_frame(
            &context,
            &rows,
            &pins,
            vec![egui::Event::AccessKitActionRequest(
                egui::accesskit::ActionRequest {
                    action: egui::accesskit::Action::Click,
                    target_tree: egui::accesskit::TreeId::ROOT,
                    target_node: node_id,
                    data: None,
                },
            )],
        );
        assert_eq!(
            output,
            Output {
                unpin: Some(3),
                ..Output::default()
            }
        );
    }

    #[test]
    fn sibling_panels_have_separate_rows_in_tree_and_search() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        rows.push(Row {
            target: Target::Pane { tab: 1, pane: 4 },
            focused: false,
            ..rows[3].clone()
        });
        let mut flat = rows.clone();
        flat.remove(2);
        for row in &mut flat[2..] {
            row.depth -= 1;
        }
        frame(&context, &rows, Vec::new(), false);
        let disclosure = context
            .read_response(egui::Id::new(("outliner-disclosure", rows[2].target)))
            .unwrap()
            .rect;
        assert_eq!(click(&context, &rows, disclosure.center(), false), None);
        for tree in [&rows, &flat] {
            for _ in 0..2 {
                frame(&context, tree, Vec::new(), false);
            }
            let (output, _) = frame(&context, tree, Vec::new(), false);
            assert_eq!(output.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Tests")).count(), 2);
            let panels = &tree[tree.len() - 2..];
            let first = bounds(&output, &panels[0]);
            let second = bounds(&output, &panels[1]);
            assert!(first.bottom() < second.top());
            assert_eq!(first.left(), second.left());
            for row in panels {
                let rect = bounds(&output, row);
                assert_eq!(
                    click(
                        &context,
                        tree,
                        rect.right_center() - Vec2::new(10.0, 0.0),
                        false
                    ),
                    Some(row.target)
                );
            }
        }
        let mut search = SearchState::default();
        search.start();
        search.query = "tst".into();
        for _ in 0..2 {
            search_frame(&context, &rows, &[], &mut search, Default::default());
        }
        let (output, _, _) = search_frame(&context, &rows, &[], &mut search, Default::default());
        assert_eq!(output.shapes.iter().filter(|shape| matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Tests")).count(), 2);
        let second = context
            .read_response(egui::Id::new(("outliner-search-result", 4_u64)))
            .unwrap()
            .rect;
        assert_eq!(
            search_click(&context, &rows, &mut search, second.center()).selected,
            Some(rows[4].target)
        );
        assert!(search.open);
        let first = context
            .read_response(egui::Id::new(("outliner-search-result", 3_u64)))
            .unwrap()
            .rect;
        assert!(first.bottom() < second.top());
        assert_eq!(
            search_click(
                &context,
                &rows,
                &mut search,
                first.right_center() - Vec2::new(10.0, 0.0)
            )
            .selected,
            Some(rows[3].target)
        );
        let (_, output, _) = search_frame(
            &context,
            &rows,
            &[],
            &mut search,
            egui::RawInput {
                events: vec![control_key(egui::Key::N, false)],
                ..Default::default()
            },
        );
        assert_eq!(output.preview, Some(rows[4].target));
    }

    #[test]
    fn rows_expose_focus_zoom_and_click_targets_at_each_level() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let rows = rows();
        frame(&context, &rows, Vec::new(), false);
        let disclosure = context
            .read_response(egui::Id::new(("outliner-disclosure", rows[2].target)))
            .unwrap()
            .rect;
        assert_eq!(click(&context, &rows, disclosure.center(), false), None);
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        for row in &rows {
            let rect = bounds(&output, row);
            assert_eq!(
                click(&context, &rows, rect.center(), false),
                Some(row.target)
            );
        }
        assert!(description(&rows[0]).starts_with("Window:"));
        assert!(description(&rows[1]).contains("Cmd+1"));
        assert!(description(&rows[2]).contains("Quad-zoom"));
        assert!(description(&rows[3]).contains("Zoom within quad-zoom · Focused"));
    }

    #[test]
    fn disclosure_clicks_only_change_visibility_and_shift_applies_to_descendants() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        let sibling: Vec<_> = rows[1..]
            .iter()
            .zip([
                Target::Tab(11),
                Target::Quad { tab: 11, node: 12 },
                Target::Pane { tab: 11, pane: 13 },
            ])
            .map(|(row, target)| Row {
                target,
                label: format!("Other {}", row.label),
                focused: false,
                ancestor: false,
                ..row.clone()
            })
            .collect();
        rows.extend(sibling);
        frame(&context, &rows, Vec::new(), false);
        let disclosure = context
            .read_response(egui::Id::new(("outliner-disclosure", rows[4].target)))
            .unwrap()
            .rect;
        assert_eq!(click(&context, &rows, disclosure.center(), false), None);
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        assert!(
            node(&output, &description(&rows[2])).is_some(),
            "quads start visible"
        );
        assert!(
            node(&output, &description(&rows[3])).is_none(),
            "panels start collapsed"
        );
        assert!(
            node(&output, &description(&rows[5])).is_none(),
            "manually collapsed branches stay closed"
        );
        let tab = &rows[4];
        let disclosure = context
            .read_response(egui::Id::new(("outliner-disclosure", tab.target)))
            .unwrap()
            .rect;
        assert!(disclosure.right() <= bounds(&output, tab).left());
        let button = node(&output, &format!("Expand {}", description(tab))).unwrap();
        assert_eq!(button.is_expanded(), Some(false));
        assert!(button.supports_action(egui::accesskit::Action::Click));

        assert_eq!(click(&context, &rows, disclosure.center(), false), None);
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        assert_eq!(
            node(&output, &format!("Collapse {}", description(tab)))
                .unwrap()
                .is_expanded(),
            Some(true)
        );
        assert!(
            node(&output, &description(&rows[5])).is_some(),
            "ordinary expand reveals the next level"
        );
        assert!(node(&output, &description(&rows[6])).is_none());

        for open in [false, true] {
            assert_eq!(
                click_with_modifiers(
                    &context,
                    &rows,
                    disclosure.center(),
                    false,
                    egui::Modifiers::SHIFT
                ),
                None
            );
            let (output, _) = frame(&context, &rows, Vec::new(), false);
            for row in &rows[5..] {
                assert_eq!(
                    node(&output, &description(row)).is_some(),
                    open,
                    "Shift-click changes every descendant level"
                );
            }
        }

        let id = egui::Id::new(("outliner-disclosure", tab.target));
        context.memory_mut(|memory| memory.request_focus(id));
        for open in [false, true] {
            for pressed in [true, false] {
                let (_, target) = frame(
                    &context,
                    &rows,
                    vec![
                        egui::Event::ModifiersChanged(egui::Modifiers::NONE),
                        egui::Event::Key {
                            key: egui::Key::Enter,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: egui::Modifiers::NONE,
                        },
                    ],
                    false,
                );
                assert_eq!(target, None);
            }
            let (output, _) = frame(&context, &rows, Vec::new(), false);
            assert_eq!(node(&output, &description(&rows[5])).is_some(), open);
            assert!(
                context.memory(|memory| memory.has_focus(id)),
                "disclosure keeps focus for repeated keyboard toggles"
            );
        }
    }

    #[test]
    fn focus_only_scrolls_enough_to_reveal_an_offscreen_row() {
        fn draw(context: &egui::Context, rows: &[Row]) -> (egui::FullOutput, egui::Id, Rect) {
            let mut scroll_id = egui::Id::NULL;
            let mut viewport = Rect::NOTHING;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(320.0, 240.0))),
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        scroll_id = ui.make_persistent_id(egui::IdSalt::new("outliner-rows"));
                        viewport = ui.available_rect_before_wrap();
                        contents(
                            ui,
                            rows,
                            &[],
                            &mut SearchState::default(),
                            [210, 110, 70],
                            &mut false,
                        );
                    });
                },
            );
            output.textures_delta.clear();
            (output, scroll_id, viewport)
        }
        let context = egui::Context::default();
        context.enable_accesskit();
        let template = rows().pop().unwrap();
        let mut rows: Vec<_> = (0..20)
            .map(|index| Row {
                target: Target::Pane {
                    tab: 1,
                    pane: index,
                },
                label: format!("Panel {index}"),
                focused: index == 0,
                ..template.clone()
            })
            .collect();
        let (_, scroll_id, _) = draw(&context, &rows);
        let mut state = egui::scroll_area::State::load(&context, scroll_id).unwrap();
        state.offset.y = 96.0;
        state.store(&context, scroll_id);
        draw(&context, &rows);

        rows[0].focused = false;
        rows[4].focused = true;
        let (output, _, viewport) = draw(&context, &rows);
        assert!(viewport.contains_rect(bounds(&output, &rows[4])));
        assert_eq!(
            egui::scroll_area::State::load(&context, scroll_id)
                .unwrap()
                .offset
                .y,
            96.0,
            "changing focus within the visible rows must preserve the viewport"
        );

        let previous = bounds(&output, &rows[10]);
        rows[4].focused = false;
        rows[10].focused = true;
        draw(&context, &rows);
        let (output, _, _) = draw(&context, &rows);
        let offset = egui::scroll_area::State::load(&context, scroll_id)
            .unwrap()
            .offset
            .y;
        let minimum = previous.bottom() - viewport.bottom() + 2.0;
        assert!(
            (offset - 96.0 - minimum).abs() <= 1.0,
            "only reveal the clipped row, allowing pixel rounding"
        );
        assert!(viewport.contains_rect(bounds(&output, &rows[10])));

        rows.splice(10..10, self::rows().into_iter().take(3));
        draw(&context, &rows);
        let (output, _, _) = draw(&context, &rows);
        assert!(
            viewport.contains_rect(bounds(&output, &rows[10])),
            "a new collapsed window is revealed after the same focused panel gains ancestors"
        );
        assert!(node(&output, &description(&rows[13])).is_none());
        assert!(node(&output, &description(&rows[12])).is_none());
    }

    #[test]
    fn focus_scrolls_to_the_visible_quad_tab_or_previously_expanded_panel() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let template = rows();
        let mut rows = Vec::new();
        for index in 0..15 {
            let tab = 100 + index * 3;
            for (level, target) in [
                Target::Tab(tab),
                Target::Quad { tab, node: tab + 1 },
                Target::Pane { tab, pane: tab + 2 },
            ]
            .into_iter()
            .enumerate()
            {
                rows.push(Row {
                    target,
                    depth: level,
                    label: format!("Entry {tab} {level}"),
                    focused: index == 0 && level == 2,
                    ancestor: index == 0 && level < 2,
                    ..template[level + 1].clone()
                });
            }
        }
        frame(&context, &rows, Vec::new(), false);
        let last = rows.len() - 1;
        for row in &mut rows[..3] {
            row.focused = false;
            row.ancestor = false;
        }
        rows[last].focused = true;
        rows[last - 1].ancestor = true;
        rows[last - 2].ancestor = true;
        for _ in 0..2 {
            frame(&context, &rows, Vec::new(), false);
        }
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        let viewport = Rect::from_min_max(Pos2::new(8.0, 8.0), Pos2::new(312.0, 232.0));
        assert!(viewport.contains_rect(bounds(&output, &rows[last - 1])));
        assert!(node(&output, &description(&rows[last])).is_none());
        let disclosure = |target| {
            context
                .read_response(egui::Id::new(("outliner-disclosure", target)))
                .unwrap()
                .rect
                .center()
        };
        assert_eq!(
            click(&context, &rows, disclosure(rows[last - 1].target), false),
            None
        );
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        assert!(node(&output, &description(&rows[last])).is_some());
        assert_eq!(
            click(&context, &rows, disclosure(rows[last - 2].target), false),
            None
        );
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        assert!(viewport.contains_rect(bounds(&output, &rows[last - 2])));
        assert!(node(&output, &description(&rows[last - 1])).is_none());

        for focused in [0, 14] {
            for (index, row) in rows.iter_mut().enumerate() {
                row.focused = index / 3 == focused && index % 3 == 2;
                row.ancestor = index / 3 == focused && index % 3 < 2;
            }
            for _ in 0..2 {
                frame(&context, &rows, Vec::new(), false);
            }
        }
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        assert!(viewport.contains_rect(bounds(&output, &rows[last - 2])));
        assert!(node(&output, &description(&rows[last - 1])).is_none());
        assert_eq!(
            click(&context, &rows, disclosure(rows[last - 2].target), false),
            None
        );
        for focused in [0, 14] {
            for (index, row) in rows.iter_mut().enumerate() {
                row.focused = index / 3 == focused && index % 3 == 2;
                row.ancestor = index / 3 == focused && index % 3 < 2;
            }
            for _ in 0..2 {
                frame(&context, &rows, Vec::new(), false);
            }
        }
        let (output, _) = frame(&context, &rows, Vec::new(), false);
        assert!(viewport.contains_rect(bounds(&output, &rows[last])));
    }

    #[test]
    fn narrow_pinned_path_keeps_every_level_and_tab_name() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows();
        rows[0].label = "Window with a very long name".repeat(5);
        rows[2].label = "Quad with a very long name".repeat(5);
        frame(&context, &rows, Vec::new(), true);
        let (output, _) = frame(&context, &rows, Vec::new(), true);
        let first = bounds(&output, &rows[0]);
        let last = bounds(&output, rows.last().unwrap());
        assert!((last.right() - first.left() - 140.0).abs() < 0.1);
        for row in &rows {
            let rect = bounds(&output, row);
            assert!(
                rect.width() > 0.0 && rect.left() >= first.left() && rect.right() <= last.right()
            );
            assert_eq!(
                click(&context, &rows, rect.center(), true),
                Some(row.target)
            );
        }
        assert!(
            output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Work")
            }),
            "tab breadcrumb paints its name even when the visible text is elided"
        );
    }

    #[test]
    fn breadcrumb_compact_names_keep_icons_and_every_click_target() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let accent = Color32::from_rgb(255, 200, 0);
        let foreground = Color32::from_rgb(120, 130, 140);
        let weak_foreground = Color32::from_rgb(90, 100, 110);
        let mut rows = rows();
        rows[2].label = "Work".into();
        rows[3].label = "Work".into();
        let draw = |rows: &[Row], events| {
            let mut selected = None;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(600.0, 240.0))),
                    events,
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        ui.visuals_mut().selection.bg_fill = accent;
                        ui.visuals_mut().override_text_color = Some(foreground);
                        ui.visuals_mut().weak_text_color = Some(weak_foreground);
                        selected = breadcrumb(ui, rows, 580.0);
                    });
                },
            );
            output.textures_delta.clear();
            (output, selected)
        };
        draw(&rows, Vec::new());
        let (output, _) = draw(&rows, Vec::new());
        let labels: Vec<_> = output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                egui::Shape::Text(text)
                    if text.galley.text() != "›" && !text.galley.text().is_empty() =>
                {
                    Some(text.galley.text())
                }
                _ => None,
            })
            .collect();
        assert_eq!(labels, ["Window 1", "Work", "Work"]);
        let background = output
            .shapes
            .iter()
            .find_map(|shape| match &shape.shape {
                egui::Shape::Rect(rect) if rect.fill == accent.gamma_multiply(0.15) => Some(rect),
                _ => None,
            })
            .unwrap();
        for shape in &output.shapes {
            if let egui::Shape::Rect(rect) = &shape.shape
                && rect.stroke.width > 0.0
            {
                assert_eq!(rect.stroke.color, foreground);
            }
            if let egui::Shape::Text(text) = &shape.shape
                && text.galley.text() == "›"
            {
                assert_eq!(text.galley.job.sections[0].format.color, weak_foreground);
            }
            if let egui::Shape::Text(text) = &shape.shape
                && text.galley.text() != "›"
            {
                assert_eq!(text.galley.job.sections[0].format.color, accent);
                assert_eq!(
                    text.galley.job.sections[0].format.font_id,
                    FontId::proportional(13.0)
                );
            }
        }
        for row in &rows {
            let rect = bounds(&output, row);
            assert!(background.rect.contains_rect(rect));
            assert!(rect.width() >= ICON_SIZE);
            let pos = rect.center();
            draw(&rows, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                let (_, selected) = draw(
                    &rows,
                    vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }],
                );
                assert_eq!(selected, (!pressed).then_some(row.target));
            }
        }
        rows[3].label = "Tests".into();
        let (output, _) = draw(&rows, Vec::new());
        assert!(
            output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Work")
            }),
            "a hidden quad name must not suppress the tab name"
        );
        rows[1].label = "Other".into();
        let (output, _) = draw(&rows, Vec::new());
        assert!(output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == "Window 1 · Work")
        }), "a hidden quad name must not suppress the window's tab suffix");
    }

    #[test]
    fn panel_rows_prefix_labels_with_agent_marks_and_leave_space() {
        for state in AGENT_STATES {
            for mode in ["window", "pin", "agents", "tree", "tab tree"] {
                let context = egui::Context::default();
                context.enable_accesskit();
                let mut rows = rows();
                rows[3].agent_state = Some(state);
                let mut output = if mode == "window" {
                    frame(&context, &rows[2..], Vec::new(), true).0
                } else if mode == "tree" {
                    frame(&context, &rows[3..], Vec::new(), false).0
                } else if mode == "tab tree" {
                    context.run_ui(Default::default(), |ui| {
                        tab_contents(ui, &rows[3..], &[], [210, 110, 70]);
                    })
                } else {
                    search_frame(
                        &context,
                        &rows,
                        if mode == "pin" { &[3] } else { &[] },
                        &mut SearchState {
                            agents_only: mode == "agents",
                            ..Default::default()
                        },
                        Default::default(),
                    )
                    .0
                };
                output.textures_delta.clear();
                let label = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) if text.galley.text() == "Tests" => Some(text),
                        _ => None,
                    })
                    .unwrap();
                let label_y = label.pos.y + label.galley.size().y / 2.0;
                let color = rgb(crate::deck::state_color(Some(state)));
                let mark = output
                    .shapes
                    .iter()
                    .filter_map(|shape| {
                        let matches = match &shape.shape {
                            egui::Shape::LineSegment { stroke, .. } => stroke.color == color,
                            egui::Shape::Circle(circle) => {
                                circle.fill == color || circle.stroke.color == color
                            }
                            _ => false,
                        };
                        let bounds = shape
                            .shape
                            .visual_bounding_rect()
                            .intersect(shape.clip_rect);
                        (matches && (bounds.center().y - label_y).abs() < ROW_HEIGHT / 2.0)
                            .then_some(bounds)
                    })
                    .reduce(|left, right| left.union(right))
                    .expect("agent state is painted");
                assert!(
                    label.pos.x - mark.right() >= CRUMB_ICON_GAP - 0.5,
                    "{mode}: {state:?}"
                );
                assert!((mark.center().y - label_y).abs() < 2.0);
                assert!(description(&rows[3]).contains("Agent:"));
            }
        }
    }

    #[test]
    fn search_keeps_each_agents_mark_with_its_own_click_target() {
        use rustty::vt::agent::State;
        for count in [2, 8] {
            let context = egui::Context::default();
            let mut rows = rows();
            let panel = rows.pop().unwrap();
            for index in 0..count {
                rows.push(Row {
                    target: Target::Pane {
                        tab: 1,
                        pane: 3 + index,
                    },
                    label: "Same".into(),
                    agent_state: Some(if index % 2 == 0 {
                        State::Working
                    } else {
                        State::NeedsInput
                    }),
                    ..panel.clone()
                });
            }
            let mut search = SearchState {
                open: true,
                query: "Same".into(),
                ..Default::default()
            };
            search_frame(&context, &rows, &[], &mut search, Default::default());
            let (output, _, _) =
                search_frame(&context, &rows, &[], &mut search, Default::default());
            for row in &rows[3..] {
                let Target::Pane { pane, .. } = row.target else {
                    unreachable!()
                };
                let rect = context
                    .read_response(egui::Id::new(("outliner-search-result", pane)))
                    .unwrap()
                    .rect;
                let label = output
                    .shapes
                    .iter()
                    .find_map(|shape| match &shape.shape {
                        egui::Shape::Text(text)
                            if text.galley.text() == "Same" && rect.contains(text.pos) =>
                        {
                            Some(text)
                        }
                        _ => None,
                    })
                    .unwrap();
                let color = rgb(crate::deck::state_color(row.agent_state));
                let marks: Vec<_> = output.shapes.iter().filter(|shape| {
                    let bounds = shape.shape.visual_bounding_rect();
                    matches!(&shape.shape, egui::Shape::LineSegment { stroke, .. } if stroke.color == color)
                        && rect.contains(bounds.center()) && bounds.right() < label.pos.x
                }).collect();
                assert_eq!(
                    marks.len(),
                    if row.agent_state == Some(State::Working) {
                        3
                    } else {
                        1
                    }
                );
                for mark in marks {
                    assert!(rect.contains_rect(mark.shape.visual_bounding_rect()));
                    assert!(
                        mark.clip_rect
                            .contains_rect(mark.shape.visual_bounding_rect())
                    );
                }
                assert_eq!(
                    search_click(
                        &context,
                        &rows,
                        &mut search,
                        label.pos + label.galley.size() / 2.0
                    )
                    .selected,
                    Some(row.target)
                );
            }
        }
    }

    #[test]
    fn compact_rows_focus_the_panel_behind_each_sibling_status() {
        for (pinned, flat) in [(false, false), (true, false), (false, true)] {
            let context = egui::Context::default();
            context.enable_accesskit();
            let mut rows = navigation_rows();
            let mut panels = rows.split_off(3);
            panels[0].agent_state = Some(AgentState::Working);
            panels[1].agent_state = Some(AgentState::Idle);
            panels[2].metadata_icons = "+".into();
            if flat {
                rows.truncate(1);
                for row in &mut panels {
                    row.depth = 1;
                }
            }
            let outside = Row {
                target: Target::Pane { tab: 1, pane: 6 },
                depth: 2,
                label: "Outside the quad".into(),
                // A second match puts the compact quad under a shared tab.
                agent_state: Some(AgentState::Working),
                ..panels[1].clone()
            };
            rows.extend_from_slice(&panels);
            if !flat {
                rows.push(outside.clone());
            }
            let mut search = SearchState {
                agents_only: !pinned,
                agent_states: vec![AgentState::Working],
                ..Default::default()
            };
            let mut frame = |events| {
                search_frame(
                    &context,
                    &rows,
                    if pinned { &[3] } else { &[] },
                    &mut search,
                    egui::RawInput {
                        screen_rect: pinned
                            .then(|| Rect::from_min_size(Pos2::ZERO, Vec2::new(220.0, 420.0))),
                        events,
                        ..Default::default()
                    },
                )
            };
            frame(Vec::new());
            let (output, _, _) = frame(Vec::new());
            let button = |row| node(&output, &format!("Focus sibling {}", description(row)));
            assert!(button(&panels[0]).is_none());
            assert!(button(&outside).is_none());
            if !pinned {
                assert!(node(&output, "Search result: Tasks").is_none());
            }
            let row_rect = context
                .read_response(egui::Id::new((
                    if pinned {
                        "outliner-pin-drop"
                    } else {
                        "outliner-search-result"
                    },
                    3_u64,
                )))
                .unwrap()
                .rect;
            for sibling in &panels[1..] {
                let button = button(sibling).unwrap();
                assert_eq!(button.role(), egui::accesskit::Role::Button);
                let bounds = button.bounds().unwrap();
                let rect = Rect::from_min_max(
                    Pos2::new(bounds.x0 as f32, bounds.y0 as f32),
                    Pos2::new(bounds.x1 as f32, bounds.y1 as f32),
                );
                assert!(row_rect.contains_rect(rect));
                assert!(output.shapes.iter().any(|shape| {
                    rect.contains(shape.shape.visual_bounding_rect().center())
                        && match &shape.shape {
                            egui::Shape::Circle(circle) => {
                                sibling.agent_state.is_some()
                                    && circle.fill
                                        == rgb(crate::deck::state_color(sibling.agent_state))
                            }
                            egui::Shape::Text(text) => text.galley.text() == sibling.metadata_icons,
                            _ => false,
                        }
                }));
                let pos = rect.center();
                assert_eq!(
                    frame(vec![egui::Event::PointerMoved(pos)]).1.hovered,
                    Some(sibling.target)
                );
                for pressed in [true, false] {
                    let result = frame(vec![egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    }])
                    .1;
                    assert_eq!(result.selected, (!pressed).then_some(sibling.target));
                    assert_eq!(result.unpin, None);
                }
            }
            assert_eq!(search.selected_pane, None);
        }
    }

    #[test]
    fn window_breadcrumb_shows_metadata_for_the_focused_panel_and_its_siblings() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = navigation_rows().split_off(2);
        let [quad, focused, sibling, outside] = rows.as_mut_slice() else {
            unreachable!()
        };
        focused.metadata_icons = "+".into();
        sibling.metadata_icons = "!".into();
        outside.depth = quad.depth;
        outside.metadata_icons = "?".into();

        frame(&context, &rows, Vec::new(), true);
        let (output, _) = frame(&context, &rows, Vec::new(), true);
        let rendered = |icon| {
            output.shapes.iter().find_map(|shape| match &shape.shape {
                egui::Shape::Text(text) if text.galley.text() == icon => Some(text),
                _ => None,
            })
        };
        let own = rendered("+").unwrap();
        let sibling = rendered("!").unwrap();
        let gap = sibling.pos.x - (own.pos.x + own.galley.size().x);
        assert!((0.0..=4.0).contains(&gap), "metadata icon gap: {gap}");
        assert!(rendered("?").is_none());

        let button = node(&output, &format!("Focus sibling {}", description(&rows[2]))).unwrap();
        let hit = button.bounds().unwrap();
        let pos = Pos2::new(
            ((hit.x0 + hit.x1) / 2.0) as f32,
            ((hit.y0 + hit.y1) / 2.0) as f32,
        );
        let path_start = bounds(&output, &rows[0]).left();
        assert!(hit.x0 >= f64::from(bounds(&output, &rows[1]).right()));
        assert!(hit.x1 <= f64::from(path_start + 140.0));
        assert_eq!(click(&context, &rows, pos, true), Some(rows[2].target));
    }

    #[test]
    fn narrow_breadcrumb_keeps_both_targets_inside_its_budget() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let mut rows = rows().split_off(2);
        rows[0].label = "Long shared name of this quadrant".repeat(5);
        rows[1].label = "Tests".into();
        frame(&context, &rows, Vec::new(), true);
        let (output, _) = frame(&context, &rows, Vec::new(), true);
        let first = bounds(&output, &rows[0]);
        let second = bounds(&output, &rows[1]);
        assert!(first.right() < second.left());
        assert!(second.width() >= ICON_SIZE + 20.0);
        assert!(second.right() - first.left() <= 140.0);
        assert!((first.width() - ICON_SIZE - 2.0 * CRUMB_PADDING).abs() < 0.1);
        assert!((second.left() - first.right() - 12.0).abs() < 0.1);
        assert!(!output.shapes.iter().any(|shape| {
            matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == rows[0].label)
        }));
        for row in &rows {
            assert_eq!(
                click(&context, &rows, bounds(&output, row).center(), true),
                Some(row.target)
            );
        }
    }

    #[test]
    fn expanded_quads_show_panel_labels_and_collapsed_quads_show_their_own_label() {
        let context = egui::Context::default();
        context.enable_accesskit();
        let rows = rows();
        frame(&context, &rows, Vec::new(), false);
        for open in [false, true, false] {
            let (output, _) = frame(&context, &rows, Vec::new(), false);
            let has_text = |label: &str| {
                output.shapes.iter().any(|shape| {
                matches!(&shape.shape, egui::Shape::Text(text) if text.galley.text() == label)
            })
            };
            assert_eq!(has_text(&rows[2].label), !open);
            assert_eq!(has_text(&rows[3].label), open);
            assert!(has_text(&rows[1].label));
            assert_eq!(
                click(&context, &rows, bounds(&output, &rows[2]).center(), false),
                Some(rows[2].target)
            );
            let disclosure = context
                .read_response(egui::Id::new(("outliner-disclosure", rows[2].target)))
                .unwrap()
                .rect;
            assert_eq!(click(&context, &rows, disclosure.center(), false), None);
        }
    }
}
