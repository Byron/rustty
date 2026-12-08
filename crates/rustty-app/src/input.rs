//! Route input to the active editor and keep physical keys separate from composed text.
use rustty::{config, vt};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};
use winit::{
    event::{ElementState, KeyEvent, Modifiers},
    keyboard::{
        Key, KeyCode, KeyLocation, ModifiersKeyState, ModifiersState, NamedKey, PhysicalKey,
    },
    platform::modifier_supplement::KeyEventExtModifierSupplement,
};

/// Windows reserves the Super key for desktop shortcuts. Link activation uses
/// Control there, while macOS follows its native Command-click convention.
pub fn link_modifier(modifiers: ModifiersState) -> bool {
    if cfg!(target_os = "windows") {
        modifiers.control_key()
    } else {
        modifiers.super_key()
    }
}

/// Share the application's Shift override between mouse buttons and scrolling.
pub fn mouse_reporting(
    terminal: &vt::Terminal,
    modifiers: ModifiersState,
    policy: config::MouseShiftCapture,
) -> bool {
    use config::MouseShiftCapture::{Always, False, Never, True};
    let capture = match policy {
        Always => true,
        Never => false,
        False | True => terminal.mouse_shift_capture().unwrap_or(policy == True),
    };
    terminal.mouse_mode != 0 && (!modifiers.shift_key() || capture)
}

/// Preserve a window's hit regions when another viewport renders on the shared context.
#[derive(Default)]
pub struct UiAreas {
    hit_test: Option<std::sync::Arc<dyn Fn(egui::Pos2) -> bool + Send + Sync>>,
}

impl UiAreas {
    pub fn capture(&mut self, context: &egui::Context) {
        let (areas, transforms) =
            context.memory(|memory| (memory.areas().clone(), memory.to_global.clone()));
        // egui exposes Areas through Memory but does not export its type.
        self.hit_test = Some(std::sync::Arc::new(move |position| {
            areas
                .layer_id_at(position, &transforms)
                .is_some_and(|layer| layer.order != egui::Order::Background)
        }));
    }

    pub fn contains(&self, position: egui::Pos2) -> bool {
        self.hit_test
            .as_ref()
            .is_some_and(|hit_test| hit_test(position))
    }

    pub fn snapshot(&self) -> Option<std::sync::Arc<dyn Fn(egui::Pos2) -> bool + Send + Sync>> {
        self.hit_test.clone()
    }
}

/// Convert precise scrolling to terminal rows without losing the momentum tail.
#[derive(Default)]
pub struct ScrollAccumulator {
    pending_rows: f64,
}

impl ScrollAccumulator {
    pub fn take_pixels(&mut self, pixels: f64, scale_factor: f64, cell_height: u32) -> isize {
        // Winit scales AppKit's logical deltas to physical pixels. Ghostty
        // instead doubles the logical delta before dividing by the cell height.
        self.pending_rows += pixels / scale_factor * 2.0 / f64::from(cell_height);
        let rows = self.pending_rows.trunc();
        self.pending_rows -= rows;
        rows as isize
    }
}

/// Keep a local selection attached to the content beneath a held pointer.
pub struct SelectionDrag {
    point: vt::GridPoint,
    position: egui::Pos2,
    press_position: egui::Pos2,
    begun: bool,
    pub deadline: Option<Instant>,
}

impl SelectionDrag {
    pub fn new(point: vt::GridPoint, position: egui::Pos2) -> Self {
        Self {
            point,
            position,
            press_position: position,
            begun: false,
            deadline: None,
        }
    }

    /// Refresh after pointer movement, scrolling, output, or a scheduled edge tick.
    /// Returns false when the gesture no longer belongs to a live screen anchor.
    pub fn refresh(
        &mut self,
        terminal: &mut vt::Terminal,
        gesture: &mut vt::selection_gesture::SelectionGesture,
        position: egui::Pos2,
        pointer: vt::selection_gesture::AutoscrollTick<'_>,
        now: Instant,
    ) -> bool {
        use vt::selection_gesture::{Autoscroll, Behavior, Drag};
        const DRAG_THRESHOLD: f32 = 6.0;
        const INTERVAL: Duration = Duration::from_millis(15);

        let [col, row] = pointer.viewport;
        let rectangular = pointer.rectangle;
        let point_at_pointer = |terminal: &vt::Terminal| {
            let screen = terminal.screen();
            screen.point(
                screen.history_len().saturating_sub(screen.viewport_offset) + row as usize,
                col as usize,
            )
        };
        let Some((anchor, point)) = gesture.anchor(terminal).zip(point_at_pointer(terminal)) else {
            self.deadline = None;
            gesture.reset(terminal);
            terminal.screen_mut().selection = None;
            return false;
        };
        // A stationary pointer can also start selecting when content scrolls beneath it.
        self.begun |= self.press_position.distance_sq(position) >= DRAG_THRESHOLD * DRAG_THRESHOLD
            || (self.position == position && self.point != point);
        self.position = position;
        self.point = point;
        if !self.begun {
            return true;
        }

        let previous_direction = gesture.autoscroll();
        let mut selected = gesture.drag(
            terminal,
            Drag {
                point,
                xpos: pointer.xpos,
                ypos: pointer.ypos,
                rectangle: pointer.rectangle,
                word_boundaries: pointer.word_boundaries,
                geometry: pointer.geometry,
            },
        );
        let direction = gesture.autoscroll();
        let scrollable = |terminal: &vt::Terminal| match direction {
            Autoscroll::None => false,
            Autoscroll::Up => terminal.screen().viewport_offset < terminal.screen().history_len(),
            Autoscroll::Down => terminal.screen().viewport_offset > 0,
        };
        if direction != previous_direction {
            self.deadline = None;
        }
        if scrollable(terminal) && self.deadline.is_some_and(|deadline| deadline <= now) {
            selected = gesture.autoscroll_tick(terminal, pointer);
            self.point = point_at_pointer(terminal).unwrap();
            self.deadline = None;
        }
        // Preserve Rustty's inclusive cell endpoints instead of VT's pixel
        // threshold, including the endpoint resolved after a scrolling tick.
        if gesture.behavior() == Behavior::Cell {
            selected = Some(vt::Selection {
                start: anchor,
                end: self.point,
                rectangular,
            });
        }
        terminal.screen_mut().selection = selected;
        self.deadline = if scrollable(terminal) {
            // A synchronized-output pause can defer this deadline; once the
            // frame is available again, resume within one ordinary interval.
            Some(self.deadline.unwrap_or(now + INTERVAL).min(now + INTERVAL))
        } else {
            None
        };
        true
    }
}

/// Use terminal word boundaries, except that a double-click selects a whole link.
pub fn selection_press(
    terminal: &mut vt::Terminal,
    gesture: &mut vt::selection_gesture::SelectionGesture,
    links: &mut vt::search::LinkMatcher,
    mut press: vt::selection_gesture::Press<'_>,
) -> Option<vt::Selection> {
    let row = terminal.screen().row_by_id(press.point.row)?;
    row.cells.get(press.point.col)?;
    press.point.col = row.cell_span(press.point.col).start;
    let point = press.point;
    let selection = gesture.press(terminal, press);
    if gesture.click_count() == 2
        && let Some(link) = links.link_at(terminal.screen(), point)
    {
        return Some(vt::Selection {
            start: link.start,
            end: link.end,
            rectangular: false,
        });
    }
    selection
}

/// Keep egui-winit's native pointer position without waking egui for terminal hover.
pub fn defer_pointer_move(raw: &mut egui::RawInput) -> Option<egui::Pos2> {
    let Some(egui::Event::PointerMoved(position)) = raw.events.last() else {
        return None;
    };
    let position = *position;
    raw.events.pop();
    Some(position)
}

/// Terminal keyboard and IME events are already handled by the native event loop.
pub fn filter_egui_events(raw: &mut egui::RawInput, ui_input: bool) {
    if ui_input {
        // Give every popup, including egui's menus, the same Escape alias.
        for event in &mut raw.events {
            if let egui::Event::Key { key, modifiers, .. } = event
                && *key == egui::Key::OpenBracket
                && modifiers.matches_logically(egui::Modifiers::CTRL)
            {
                *key = egui::Key::Escape;
                *modifiers = egui::Modifiers::NONE;
            }
        }
    } else {
        raw.events.retain(|event| {
            !matches!(
                event,
                egui::Event::Key { .. }
                    | egui::Event::Text(_)
                    | egui::Event::Paste(_)
                    | egui::Event::Copy
                    | egui::Event::Cut
                    | egui::Event::Ime(_)
            )
        });
    }
}

/// Keep UI and shortcut presses out of the terminal through their physical release.
pub fn key_is_consumed(
    consumed: &mut HashSet<PhysicalKey>,
    key: PhysicalKey,
    state: ElementState,
    ui_input: bool,
) -> bool {
    if state == ElementState::Released {
        consumed.remove(&key) || ui_input
    } else if ui_input {
        consumed.insert(key);
        true
    } else {
        consumed.contains(&key)
    }
}

/// Numbered Quad Peek targets use the same physical row/keypad keys on every layout.
pub fn peek_digit(key: PhysicalKey) -> Option<usize> {
    Some(match key {
        PhysicalKey::Code(KeyCode::Digit1 | KeyCode::Numpad1) => 0,
        PhysicalKey::Code(KeyCode::Digit2 | KeyCode::Numpad2) => 1,
        PhysicalKey::Code(KeyCode::Digit3 | KeyCode::Numpad3) => 2,
        PhysicalKey::Code(KeyCode::Digit4 | KeyCode::Numpad4) => 3,
        PhysicalKey::Code(KeyCode::Digit5 | KeyCode::Numpad5) => 4,
        PhysicalKey::Code(KeyCode::Digit6 | KeyCode::Numpad6) => 5,
        PhysicalKey::Code(KeyCode::Digit7 | KeyCode::Numpad7) => 6,
        PhysicalKey::Code(KeyCode::Digit8 | KeyCode::Numpad8) => 7,
        PhysicalKey::Code(KeyCode::Digit9 | KeyCode::Numpad9) => 8,
        _ => return None,
    })
}

/// Hint chords retain their release even when no target opened an overlay.
pub fn shortcut_tracks_release(actions: &[config::Action], ui_input: bool) -> bool {
    ui_input
        || actions.iter().any(|action| {
            matches!(
                action,
                config::Action::ToggleSplitZoom
                    | config::Action::ToggleQuadrantZoom
                    | config::Action::ToggleQuadRoot
                    | config::Action::ShowLinkHints
                    | config::Action::CopyLinkHints
            )
        })
}

/// Focus-changing shortcuts may release in another window, bypassing local key cleanup.
pub fn consume_shortcut_key(
    local: &mut HashSet<PhysicalKey>,
    global: &mut HashSet<PhysicalKey>,
    key: PhysicalKey,
    pin_navigation: bool,
    until_release: bool,
) {
    if pin_navigation {
        local.remove(&key);
        global.insert(key);
    } else if until_release {
        local.insert(key);
    }
}

/// Unregistering a held global hotkey can expose its repeats and release to Winit.
pub fn global_key_is_consumed(
    consumed: &mut HashSet<PhysicalKey>,
    key: PhysicalKey,
    state: ElementState,
    repeat: bool,
) -> bool {
    // Carbon normally consumes the release itself. A fresh raw press therefore
    // clears any record left behind by a completed native hotkey chord.
    if state == ElementState::Pressed && !repeat {
        consumed.remove(&key);
    }
    key_is_consumed(consumed, key, state, false)
}

/// Find keeps application navigation available while text-editing shortcuts stay in egui.
pub fn search_shortcut(action: &config::Action) -> bool {
    use config::Action::*;
    matches!(
        action,
        StartSearch
            | ShowLinkHints
            | CopyLinkHints
            | EndSearch
            | SearchSelection
            | NavigateSearch { .. }
            | NewWindow
            | NewTab
            | NewSplit(_)
            | CloseSurface
            | CloseTab
            | CloseWindow
            | CloseAllWindows
            | Quit
            | GotoSplit(_)
            | ResizeSplit { .. }
            | EqualizeSplits
            | ToggleSplitZoom
            | ToggleQuadrantZoom
            | ToggleQuadRoot
            | ToggleQuickTerminal
            | ToggleFullscreen
            | ToggleBackgroundOpacity
            | ToggleCommandPalette
            | ToggleOutliner
            | TogglePin
            | GotoPin(_)
            | Themes
            | SetWindowTheme(_)
            | StreamDeck(_)
            | NextTab
            | PreviousTab
            | LastTab
            | GotoTab(_)
            | MoveTab(_)
            | ReloadConfig
            | OpenConfig
            | OpenLayout
            | IncreaseFontSize(_)
            | DecreaseFontSize(_)
            | ResetFontSize
    )
}

/// Native menu shortcuts bypass keyboard events, so feed the owning UI explicitly.
pub fn edit_menu_action(
    raw: &mut egui::RawInput,
    action: &config::Action,
    ui_input: bool,
    clipboard: Option<String>,
) -> bool {
    if !ui_input {
        return false;
    }
    match action {
        config::Action::CopyToClipboard => raw.events.push(egui::Event::Copy),
        config::Action::PasteFromClipboard | config::Action::PasteFromSelection => {
            if let Some(text) = clipboard {
                raw.events.push(egui::Event::Paste(text));
            }
        }
        config::Action::SelectAll | config::Action::Undo | config::Action::Redo => {
            let key = if *action == config::Action::SelectAll {
                egui::Key::A
            } else {
                egui::Key::Z
            };
            // A menu click has no real key release to clear egui's held-key state.
            for pressed in [true, false] {
                raw.events.push(egui::Event::Key {
                    key,
                    physical_key: None,
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers {
                        command: true,
                        mac_cmd: cfg!(target_os = "macos"),
                        ctrl: !cfg!(target_os = "macos"),
                        shift: *action == config::Action::Redo,
                        ..Default::default()
                    },
                });
            }
        }
        _ => return false,
    }
    true
}

/// Focus a newly opened editor before it emits this frame's IME output.
pub fn text_edit(
    ui: &mut egui::Ui,
    text: &mut String,
    id: egui::Id,
    request_focus: bool,
) -> egui::Response {
    if request_focus && !ui.memory(|memory| memory.has_focus(id)) {
        ui.memory_mut(|memory| memory.request_focus(id));
    }
    ui.add(egui::TextEdit::singleline(text).id(id))
}

/// Share egui-winit's IME lifecycle with search fields and popup editors.
pub fn terminal_input(response: &egui::Response, cursor_rect: Option<egui::Rect>, ui_input: bool) {
    if ui_input {
        return;
    }
    // Native focus changes must not request widget focus again and interrupt composition.
    if !response.ctx.memory(|memory| memory.has_focus(response.id)) {
        response.request_focus();
    }
    if let Some(cursor_rect) = cursor_rect {
        response.ctx.output_mut(|output| {
            output.ime = Some(egui::output::IMEOutput {
                purpose: egui::IMEPurpose::Normal,
                // egui-winit 0.36 uses rect, not cursor_rect, for the native candidate area.
                rect: cursor_rect,
                cursor_rect,
                should_interrupt_composition: false,
            });
        });
    }
}

pub fn modifiers(m: ModifiersState) -> config::Modifiers {
    config::Modifiers {
        shift: m.shift_key(),
        control: m.control_key(),
        alt: m.alt_key(),
        super_key: m.super_key(),
    }
}

pub fn terminal_modifiers(m: ModifiersState) -> vt::Modifiers {
    vt::Modifiers {
        shift: m.shift_key(),
        control: m.control_key(),
        alt: m.alt_key(),
        super_key: m.super_key(),
        ..Default::default()
    }
}

/// IME commits have text but no physical key; use the shared terminal encoder.
pub fn terminal_text(terminal: &vt::Terminal, text: String) -> Vec<u8> {
    let mut event = vt::KeyEvent::new(vt::Key::Unidentified);
    event.text = Some(text);
    terminal.encode_key(&event)
}

/// Encode keyboard input and reveal the prompt when typing into the terminal.
pub fn encode_terminal_key(
    terminal: &mut vt::Terminal,
    event: &vt::KeyEvent,
    options: vt::KeyEncodeOptions,
) -> Vec<u8> {
    let bytes = terminal.encode_key_with_options(event, options);
    // Modifier reports are useful to applications, but do not imply typing.
    if !bytes.is_empty()
        && event.action != vt::KeyAction::Release
        && !matches!(
            event.key,
            vt::Key::Shift
                | vt::Key::ShiftRight
                | vt::Key::Control
                | vt::Key::ControlRight
                | vt::Key::Alt
                | vt::Key::AltRight
                | vt::Key::Super
                | vt::Key::SuperRight
        )
    {
        let screen = terminal.screen_mut();
        screen.viewport_offset = 0;
        screen.selection = None;
    }
    bytes
}

pub fn terminal_key(
    event: &KeyEvent,
    modifiers: Modifiers,
    composing: bool,
    options: vt::KeyEncodeOptions,
) -> Option<vt::KeyEvent> {
    let unmodified = event.key_without_modifiers();
    // Num Lock can turn a numpad digit into a navigation key.
    let logical = if event.location == KeyLocation::Numpad {
        &event.logical_key
    } else {
        &unmodified
    };
    let key = terminal_key_code(logical, event.physical_key, event.location);
    let text = terminal_key_text(event.text.as_deref());
    if key == vt::Key::Unidentified && text.is_none() {
        return None;
    }
    let mods = key_modifiers(key, event.state, modifiers);
    Some(vt::KeyEvent {
        key,
        text: text.map(str::to_owned),
        modifiers: terminal_modifiers(mods),
        consumed_modifiers: consumed_modifiers(&unmodified, text, mods, options),
        action: if event.state == ElementState::Released {
            vt::KeyAction::Release
        } else if event.repeat {
            vt::KeyAction::Repeat
        } else {
            vt::KeyAction::Press
        },
        unshifted: unmodified.to_text().and_then(|text| text.chars().next()),
        composing,
    })
}

fn terminal_key_text(text: Option<&str>) -> Option<&str> {
    // Winit attaches control text to Tab/Enter/Backspace. Let the VT encoder
    // encode these keys with their modifiers, matching Ghostty's keyEventText.
    text.filter(|text| {
        text.as_bytes()
            .first()
            .is_some_and(|b| !b.is_ascii_control())
    })
}

fn key_modifiers(key: vt::Key, state: ElementState, modifiers: Modifiers) -> ModifiersState {
    let mods = modifiers.state();
    if !cfg!(target_os = "macos") {
        return mods;
    }
    // Winit emits macOS modifier key events before ModifiersChanged. Update
    // that key's bit without losing an independently held opposite modifier.
    let (flag, opposite) = match key {
        vt::Key::Shift => (ModifiersState::SHIFT, modifiers.rshift_state()),
        vt::Key::ShiftRight => (ModifiersState::SHIFT, modifiers.lshift_state()),
        vt::Key::Control => (ModifiersState::CONTROL, modifiers.rcontrol_state()),
        vt::Key::ControlRight => (ModifiersState::CONTROL, modifiers.lcontrol_state()),
        vt::Key::Alt => (ModifiersState::ALT, modifiers.ralt_state()),
        vt::Key::AltRight => (ModifiersState::ALT, modifiers.lalt_state()),
        vt::Key::Super => (ModifiersState::SUPER, modifiers.rsuper_state()),
        vt::Key::SuperRight => (ModifiersState::SUPER, modifiers.lsuper_state()),
        _ => return mods,
    };
    let mut mods = mods;
    mods.set(
        flag,
        state == ElementState::Pressed || opposite == ModifiersKeyState::Pressed,
    );
    mods
}

pub fn option_as_alt(
    mode: config::OptionAsAlt,
    left: ModifiersKeyState,
    right: ModifiersKeyState,
) -> bool {
    match mode {
        config::OptionAsAlt::False => false,
        config::OptionAsAlt::True => true,
        config::OptionAsAlt::Left => left == ModifiersKeyState::Pressed,
        config::OptionAsAlt::Right => right == ModifiersKeyState::Pressed,
    }
}

fn consumed_modifiers(
    unmodified: &Key,
    text: Option<&str>,
    mods: ModifiersState,
    options: vt::KeyEncodeOptions,
) -> vt::Modifiers {
    let text = text.filter(|text| !text.is_empty());
    // Winit exposes no consumed-modifier mask. Match AppKit's text translation:
    // Shift and composing Option contribute; Control and Command never do.
    vt::Modifiers {
        shift: mods.shift_key()
            && text.is_some_and(|text| {
                cfg!(target_os = "macos") || Some(text) != unmodified.to_text()
            }),
        alt: mods.alt_key()
            && text.is_some_and(|text| {
                if cfg!(target_os = "macos") {
                    !options.macos_option_as_alt
                } else {
                    !text.is_ascii() && Some(text) != unmodified.to_text()
                }
            }),
        ..Default::default()
    }
}

fn terminal_key_code(logical: &Key, physical: PhysicalKey, location: KeyLocation) -> vt::Key {
    let key = match logical {
        Key::Character(text) => text.chars().next().map(vt::Key::Char),
        Key::Named(key) => terminal_named_key(*key),
        _ => None,
    }
    .unwrap_or(vt::Key::Unidentified);
    match (location, logical, key) {
        (KeyLocation::Right, _, vt::Key::Shift) => return vt::Key::ShiftRight,
        (KeyLocation::Right, _, vt::Key::Control) => return vt::Key::ControlRight,
        (KeyLocation::Right, _, vt::Key::Alt) => return vt::Key::AltRight,
        (KeyLocation::Right, _, vt::Key::Super) => return vt::Key::SuperRight,
        (KeyLocation::Numpad, _, vt::Key::Left) => return vt::Key::KeypadLeft,
        (KeyLocation::Numpad, _, vt::Key::Right) => return vt::Key::KeypadRight,
        (KeyLocation::Numpad, _, vt::Key::Up) => return vt::Key::KeypadUp,
        (KeyLocation::Numpad, _, vt::Key::Down) => return vt::Key::KeypadDown,
        (KeyLocation::Numpad, _, vt::Key::PageUp) => return vt::Key::KeypadPageUp,
        (KeyLocation::Numpad, _, vt::Key::PageDown) => return vt::Key::KeypadPageDown,
        (KeyLocation::Numpad, _, vt::Key::Home) => return vt::Key::KeypadHome,
        (KeyLocation::Numpad, _, vt::Key::End) => return vt::Key::KeypadEnd,
        (KeyLocation::Numpad, _, vt::Key::Insert) => return vt::Key::KeypadInsert,
        (KeyLocation::Numpad, _, vt::Key::Delete) => return vt::Key::KeypadDelete,
        (KeyLocation::Numpad, Key::Named(NamedKey::Clear), _) => return vt::Key::KeypadBegin,
        (KeyLocation::Numpad, _, vt::Key::Enter) => return vt::Key::KeypadEnter,
        (KeyLocation::Numpad, _, vt::Key::Char(n @ '0'..='9')) => {
            return vt::Key::Keypad(n as u8 - b'0');
        }
        _ => {}
    }
    match physical {
        PhysicalKey::Code(KeyCode::ShiftRight) => vt::Key::ShiftRight,
        PhysicalKey::Code(KeyCode::ControlRight) => vt::Key::ControlRight,
        PhysicalKey::Code(KeyCode::AltRight) => vt::Key::AltRight,
        PhysicalKey::Code(KeyCode::SuperRight) => vt::Key::SuperRight,
        PhysicalKey::Code(KeyCode::NumpadEnter) => vt::Key::KeypadEnter,
        PhysicalKey::Code(KeyCode::NumpadDecimal) => vt::Key::KeypadDecimal,
        PhysicalKey::Code(KeyCode::NumpadAdd) => vt::Key::KeypadAdd,
        PhysicalKey::Code(KeyCode::NumpadSubtract) => vt::Key::KeypadSubtract,
        PhysicalKey::Code(KeyCode::NumpadMultiply) => vt::Key::KeypadMultiply,
        PhysicalKey::Code(KeyCode::NumpadDivide) => vt::Key::KeypadDivide,
        PhysicalKey::Code(KeyCode::NumpadEqual) => vt::Key::KeypadEqual,
        PhysicalKey::Code(KeyCode::NumpadComma) => vt::Key::KeypadSeparator,
        PhysicalKey::Code(KeyCode::Numpad0) => vt::Key::Keypad(0),
        PhysicalKey::Code(KeyCode::Numpad1) => vt::Key::Keypad(1),
        PhysicalKey::Code(KeyCode::Numpad2) => vt::Key::Keypad(2),
        PhysicalKey::Code(KeyCode::Numpad3) => vt::Key::Keypad(3),
        PhysicalKey::Code(KeyCode::Numpad4) => vt::Key::Keypad(4),
        PhysicalKey::Code(KeyCode::Numpad5) => vt::Key::Keypad(5),
        PhysicalKey::Code(KeyCode::Numpad6) => vt::Key::Keypad(6),
        PhysicalKey::Code(KeyCode::Numpad7) => vt::Key::Keypad(7),
        PhysicalKey::Code(KeyCode::Numpad8) => vt::Key::Keypad(8),
        PhysicalKey::Code(KeyCode::Numpad9) => vt::Key::Keypad(9),
        _ => key,
    }
}

fn terminal_named_key(key: NamedKey) -> Option<vt::Key> {
    Some(match key {
        NamedKey::Space => vt::Key::Char(' '),
        NamedKey::Enter => vt::Key::Enter,
        NamedKey::Tab => vt::Key::Tab,
        NamedKey::Backspace => vt::Key::Backspace,
        NamedKey::Escape => vt::Key::Escape,
        NamedKey::ArrowUp => vt::Key::Up,
        NamedKey::ArrowDown => vt::Key::Down,
        NamedKey::ArrowLeft => vt::Key::Left,
        NamedKey::ArrowRight => vt::Key::Right,
        NamedKey::Home => vt::Key::Home,
        NamedKey::End => vt::Key::End,
        NamedKey::PageUp => vt::Key::PageUp,
        NamedKey::PageDown => vt::Key::PageDown,
        NamedKey::Insert => vt::Key::Insert,
        NamedKey::Delete => vt::Key::Delete,
        NamedKey::Help => vt::Key::Help,
        NamedKey::ContextMenu => vt::Key::ContextMenu,
        NamedKey::CapsLock => vt::Key::CapsLock,
        NamedKey::NumLock => vt::Key::NumLock,
        NamedKey::ScrollLock => vt::Key::ScrollLock,
        NamedKey::PrintScreen => vt::Key::PrintScreen,
        NamedKey::Pause => vt::Key::Pause,
        NamedKey::Shift => vt::Key::Shift,
        NamedKey::Control => vt::Key::Control,
        NamedKey::Alt => vt::Key::Alt,
        NamedKey::Super => vt::Key::Super,
        key => vt::Key::Function(format!("{key:?}").strip_prefix('F')?.parse().ok()?),
    })
}

fn physical_name(code: PhysicalKey) -> String {
    let PhysicalKey::Code(code) = code else {
        return String::new();
    };
    match code {
        KeyCode::Backquote => "`".into(),
        KeyCode::Space => " ".into(),
        KeyCode::Minus => "-".into(),
        KeyCode::Equal => "=".into(),
        KeyCode::BracketLeft => "[".into(),
        KeyCode::BracketRight => "]".into(),
        KeyCode::Backslash => "\\".into(),
        KeyCode::Semicolon => ";".into(),
        KeyCode::Quote => "'".into(),
        KeyCode::Comma => ",".into(),
        KeyCode::Period => ".".into(),
        KeyCode::Slash => "/".into(),
        _ => normalize_name(&format!("{code:?}")),
    }
}

fn normalize_name(name: &str) -> String {
    match name {
        "space" | "Space" => " ".into(),
        "backquote" | "Backquote" => "`".into(),
        "ArrowLeft" => "arrow_left".into(),
        "ArrowRight" => "arrow_right".into(),
        "ArrowUp" => "arrow_up".into(),
        "ArrowDown" => "arrow_down".into(),
        "PageUp" => "page_up".into(),
        "PageDown" => "page_down".into(),
        _ => name
            .strip_prefix("Key")
            .or_else(|| name.strip_prefix("key_"))
            .or_else(|| name.strip_prefix("Digit"))
            .or_else(|| name.strip_prefix("digit_"))
            .unwrap_or(name)
            .to_lowercase(),
    }
}

pub fn matches(trigger: &config::KeyTrigger, event: &KeyEvent, mods: ModifiersState) -> bool {
    if trigger.modifiers != modifiers(mods) {
        return false;
    }
    if trigger.key == "catch_all" {
        return true;
    }
    let wanted = normalize_name(&trigger.key);
    if trigger.physical {
        return wanted == physical_name(event.physical_key);
    }
    let key = event.key_without_modifiers();
    let actual = match key {
        Key::Character(text) => normalize_name(&text),
        Key::Named(name) => normalize_name(&format!("{name:?}")),
        _ => return false,
    };
    wanted == actual
}

/// A modifier-only peek ends as soon as any initiating modifier is released.
pub fn chord_held(chord: config::Modifiers, current: config::Modifiers) -> bool {
    (!chord.shift || current.shift)
        && (!chord.control || current.control)
        && (!chord.alt || current.alt)
        && (!chord.super_key || current.super_key)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quad_peek_digits_share_targets_and_consume_tails_after_prefix_release() {
        use crate::workspace::{Rect, Tab};
        for (index, pair) in [
            [KeyCode::Digit1, KeyCode::Numpad1],
            [KeyCode::Digit2, KeyCode::Numpad2],
            [KeyCode::Digit3, KeyCode::Numpad3],
            [KeyCode::Digit4, KeyCode::Numpad4],
            [KeyCode::Digit5, KeyCode::Numpad5],
            [KeyCode::Digit6, KeyCode::Numpad6],
            [KeyCode::Digit7, KeyCode::Numpad7],
            [KeyCode::Digit8, KeyCode::Numpad8],
            [KeyCode::Digit9, KeyCode::Numpad9],
        ]
        .into_iter()
        .enumerate()
        {
            for key in pair {
                assert_eq!(peek_digit(PhysicalKey::Code(key)), Some(index));
            }
        }
        for key in [KeyCode::Digit0, KeyCode::Numpad0, KeyCode::KeyA] {
            assert_eq!(peek_digit(PhysicalKey::Code(key)), None);
        }
        for key in [KeyCode::Digit2, KeyCode::Numpad2].map(PhysicalKey::Code) {
            let mut tab = Tab::new(1, 10, "/tmp".into());
            tab.root.split(10, 20, 100, config::Direction::Right);
            tab.root.split(10, 30, 101, config::Direction::Down);
            tab.root.split(20, 40, 102, config::Direction::Down);
            tab.zoom = Some(10);
            tab.quadrant_zoom = Some(10);
            let mut peek = tab
                .begin_peek(config::Modifiers {
                    control: true,
                    alt: true,
                    ..Default::default()
                })
                .unwrap();
            let mut consumed = HashSet::from([key]);
            let target = tab.select_peek_target(
                &mut peek,
                peek_digit(key).unwrap(),
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                },
                [50.0, 50.0],
            );
            assert_eq!(target, Some(20));
            assert_eq!(tab.finish_peek(peek), 20);
            assert_eq!(tab.quadrant_zoom, Some(20));
            assert!(global_key_is_consumed(
                &mut consumed,
                key,
                ElementState::Pressed,
                true
            ));
            assert!(global_key_is_consumed(
                &mut consumed,
                key,
                ElementState::Released,
                false
            ));
            assert!(!global_key_is_consumed(
                &mut consumed,
                key,
                ElementState::Pressed,
                false
            ));
        }
    }

    #[test]
    fn empty_hint_shortcuts_consume_repeats_and_release_without_ui_focus() {
        for action in [config::Action::ShowLinkHints, config::Action::CopyLinkHints] {
            let key = PhysicalKey::Code(winit::keyboard::KeyCode::KeyH);
            let mut local = HashSet::new();
            let mut global = HashSet::new();
            consume_shortcut_key(
                &mut local,
                &mut global,
                key,
                false,
                shortcut_tracks_release(&[action], false),
            );
            assert!(key_is_consumed(
                &mut local,
                key,
                ElementState::Pressed,
                false
            ));
            assert!(key_is_consumed(
                &mut local,
                key,
                ElementState::Released,
                false
            ));
            assert!(!key_is_consumed(
                &mut local,
                key,
                ElementState::Pressed,
                false
            ));
        }
    }

    #[test]
    fn popup_escape_alias_preserves_key_lifecycle_and_other_shortcuts() {
        let events: Vec<_> = [(true, false), (true, true), (false, false)]
            .into_iter()
            .map(|(pressed, repeat)| egui::Event::Key {
                key: egui::Key::OpenBracket,
                physical_key: Some(egui::Key::OpenBracket),
                pressed,
                repeat,
                modifiers: egui::Modifiers::CTRL,
            })
            .collect();
        let mut raw = egui::RawInput {
            events: events.clone(),
            ..Default::default()
        };
        filter_egui_events(&mut raw, true);
        for (original, mapped) in events.iter().zip(&raw.events) {
            let egui::Event::Key {
                pressed, repeat, ..
            } = *original
            else {
                unreachable!()
            };
            assert_eq!(
                *mapped,
                egui::Event::Key {
                    key: egui::Key::Escape,
                    physical_key: Some(egui::Key::OpenBracket),
                    pressed,
                    repeat,
                    modifiers: egui::Modifiers::NONE,
                }
            );
        }
        let ordinary_bracket = egui::Event::Key {
            key: egui::Key::OpenBracket,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        };
        raw.events = vec![ordinary_bracket.clone()];
        filter_egui_events(&mut raw, true);
        assert_eq!(raw.events, [ordinary_bracket]);
        filter_egui_events(&mut raw, false);
        assert!(raw.events.is_empty());
    }

    #[test]
    fn precise_scroll_preserves_small_deltas_and_the_decaying_tail() {
        let cell_height = 32;
        for sign in [1.0, -1.0] {
            let mut scroll = ScrollAccumulator::default();
            for (rows, expected) in [
                (0.25, 0),
                (0.25, 0),
                (0.0, 0), // Finger release must not discard the pending half row.
                (-0.125, 0),
                (0.25, 0),
                (0.375, 1),
                (1.5, 1),
                (0.75, 1),
                (0.375, 0),
                (0.1875, 0),
                (0.125, 0),
                (0.0625, 1), // The smallest momentum event still completes a row.
                (0.0, 0),
            ] {
                assert_eq!(
                    scroll.take_pixels(sign * rows * f64::from(cell_height), 2.0, cell_height),
                    expected * sign as isize,
                    "{sign} {rows}"
                );
            }
        }
    }

    #[test]
    fn precise_scroll_matches_ghostty_scaling_and_keeps_panes_independent() {
        for scale in [1.0, 2.0] {
            let mut first = ScrollAccumulator::default();
            let mut second = ScrollAccumulator::default();
            let cell_height = (16.0 * scale) as u32;
            // Winit supplies physical pixels; Ghostty doubles logical points.
            let pixels = 6.0 * scale;
            assert_eq!(first.take_pixels(pixels, scale, cell_height), 0);
            assert_eq!(second.take_pixels(0.0, scale, cell_height), 0);
            assert_eq!(second.take_pixels(pixels, scale, cell_height), 0);
            assert_eq!(
                first.take_pixels(pixels, scale, cell_height),
                if scale == 1.0 { 1 } else { 0 }
            );
            assert_eq!(first.take_pixels(pixels, scale, cell_height), 1);
            assert_eq!(second.take_pixels(-pixels, scale, cell_height), 0);
            assert_eq!(second.take_pixels(0.0, scale, cell_height), 0);
        }
    }

    #[test]
    fn shift_mouse_capture_follows_application_requests_and_user_overrides() {
        use config::MouseShiftCapture::{Always, False, Never, True};
        for (policy, expected) in [
            (False, [false, false, true]),
            (True, [true, false, true]),
            (Never, [false, false, false]),
            (Always, [true, true, true]),
        ] {
            for (request, expected) in [b"".as_slice(), b"\x1b[>0s", b"\x1b[>1s"]
                .into_iter()
                .zip(expected)
            {
                let mut terminal = vt::Terminal::new(10, 6, 0);
                terminal.feed(b"\x1b[?1002h\x1b[?1006h");
                terminal.feed(request);
                assert_eq!(
                    mouse_reporting(&terminal, ModifiersState::SHIFT, policy),
                    expected,
                    "{policy:?} {request:?}",
                );
                assert!(mouse_reporting(&terminal, ModifiersState::empty(), policy));
                terminal.feed(b"\x1b[?1002l");
                assert!(!mouse_reporting(&terminal, ModifiersState::SHIFT, policy));
            }
        }
    }

    #[test]
    fn ui_hit_regions_belong_to_their_viewport_after_another_window_renders() {
        let context = egui::Context::default();
        let first = egui::ViewportId::from_hash_of("first");
        let second = egui::ViewportId::from_hash_of("second");
        let draw = |viewport| {
            for _ in 0..2 {
                let mut raw = egui::RawInput {
                    viewport_id: viewport,
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(320.0, 240.0),
                    )),
                    ..Default::default()
                };
                for id in [first, second] {
                    raw.viewports.entry(id).or_default();
                }
                let mut output = context.run_ui(raw, |root| {
                    egui::CentralPanel::default().show(root, |_| {});
                    if viewport == first {
                        for (id, x, interactive) in
                            [("outliner", 20.0, true), ("tooltip", 160.0, false)]
                        {
                            egui::Area::new(egui::Id::new(id))
                                .fixed_pos(egui::pos2(x, 20.0))
                                .interactable(interactive)
                                .show(root.ctx(), |ui| {
                                    ui.allocate_space(egui::vec2(80.0, 80.0));
                                });
                        }
                    }
                });
                output.textures_delta.clear();
            }
            let mut areas = UiAreas::default();
            areas.capture(&context);
            areas
        };
        let first_areas = draw(first);
        let first_snapshot = first_areas.snapshot().unwrap();
        let second_areas = draw(second);
        let point = egui::pos2(40.0, 40.0);
        assert!(first_areas.contains(point));
        assert!(first_snapshot(point));
        assert!(!first_areas.contains(egui::pos2(180.0, 40.0)));
        assert!(!second_areas.contains(point));
        let _ = draw(first);
        assert!(
            context
                .layer_id_at(point)
                .is_some_and(|layer| layer.order != egui::Order::Background)
        );
        assert!(!second_areas.contains(point));
        assert!(first_areas.contains(point));
    }

    #[test]
    fn passive_pointer_motion_does_not_restart_egui_repaints_or_discard_clicks() {
        let context = egui::Context::default();
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(600.0, 400.0));
        let mut time = 0.0;
        let mut draw = |events| {
            time += 0.1;
            let mut clicked = false;
            let mut output = context.run_ui(
                egui::RawInput {
                    screen_rect: Some(rect),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |root| {
                    egui::CentralPanel::default().show(root, |ui| {
                        clicked = ui
                            .interact(
                                rect,
                                egui::Id::new("terminal"),
                                egui::Sense::click_and_drag(),
                            )
                            .clicked();
                    });
                },
            );
            output.textures_delta.clear();
            clicked
        };
        // Entering the terminal is delivered normally, then the UI settles.
        draw(vec![egui::Event::PointerMoved(egui::pos2(10.0, 10.0))]);
        for _ in 0..4 {
            draw(Vec::new());
        }
        assert!(!context.has_requested_repaint());
        let mut raw = egui::RawInput::default();
        let mut latest = None;
        for frame in 0..10 {
            for pixel in 0..100 {
                raw.events.push(egui::Event::PointerMoved(egui::pos2(
                    20.0 + pixel as f32,
                    20.0 + frame as f32,
                )));
                latest = defer_pointer_move(&mut raw);
                assert!(raw.events.is_empty());
            }
            // An unrelated redraw, such as cursor blinking, must stay idle afterward.
            draw(std::mem::take(&mut raw.events));
            assert!(!context.has_requested_repaint());
        }
        // egui-winit's button event carries the latest native coordinates, even
        // when the intervening terminal hover events were deferred.
        let position = latest.unwrap();
        raw.events.push(egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        });
        raw.events.push(egui::Event::PointerMoved(position));
        assert_eq!(defer_pointer_move(&mut raw), Some(position));
        assert_eq!(raw.events.len(), 1);
        draw(std::mem::take(&mut raw.events));
        assert_eq!(
            context.input(|input| input.pointer.latest_pos()),
            Some(position)
        );
        assert!(draw(vec![egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }]));
    }

    fn selection_pointer(
        viewport: [u32; 2],
        position: egui::Pos2,
    ) -> vt::selection_gesture::AutoscrollTick<'static> {
        vt::selection_gesture::AutoscrollTick {
            viewport,
            xpos: f64::from(position.x),
            ypos: f64::from(position.y),
            rectangle: false,
            word_boundaries: vt::selection::DEFAULT_WORD_BOUNDARIES,
            geometry: vt::selection_gesture::Geometry {
                columns: 20,
                cell_width: 10,
                padding_left: 0,
                screen_height: 60,
            },
        }
    }

    fn begin_selection_drag(
        terminal: &mut vt::Terminal,
        viewport: [u32; 2],
        position: egui::Pos2,
        behavior: vt::selection_gesture::Behavior,
    ) -> (SelectionDrag, vt::selection_gesture::SelectionGesture) {
        use vt::selection_gesture::{Press, SelectionGesture};
        let row = terminal
            .screen()
            .viewport()
            .nth(viewport[1] as usize)
            .unwrap()
            .id;
        let point = vt::GridPoint {
            row,
            col: viewport[0] as usize,
        };
        let mut gesture = SelectionGesture::default();
        let selected = gesture.press(
            terminal,
            Press {
                time: Some(0),
                point,
                xpos: f64::from(position.x),
                ypos: f64::from(position.y),
                max_distance: 10.0,
                repeat_interval: 500,
                word_boundaries: vt::selection::DEFAULT_WORD_BOUNDARIES,
                behaviors: [behavior; 3],
            },
        );
        terminal.screen_mut().selection = selected;
        (SelectionDrag::new(point, position), gesture)
    }

    #[test]
    fn selection_requires_six_logical_pixels_and_can_select_one_cell() {
        let mut terminal = vt::Terminal::new(20, 3, 100);
        let press = egui::pos2(28.0, 30.0);
        let (mut drag, mut gesture) = begin_selection_drag(
            &mut terminal,
            [2, 1],
            press,
            vt::selection_gesture::Behavior::Cell,
        );
        let anchor = gesture.anchor(&terminal).unwrap();
        let now = Instant::now();
        // A tiny move across a cell boundary can be repeated before mouse-up.
        for (x, y, col) in [
            (28.0, 30.0, 2),
            (29.0, 30.0, 2),
            (30.0, 30.0, 3),
            (30.0, 30.0, 3),
            (33.0, 30.0, 3),
            (28.0, 35.0, 2),
        ] {
            let position = egui::pos2(x, y);
            assert!(drag.refresh(
                &mut terminal,
                &mut gesture,
                position,
                selection_pointer([col, 1], position),
                now,
            ));
            assert!(terminal.screen().selection_text().is_none());
            assert!(drag.deadline.is_none());
        }
        let within_cell = egui::pos2(28.0, 36.0);
        for (position, viewport, rectangular) in [
            (within_cell, [2, 1], false),
            (within_cell, [2, 1], false),
            (egui::pos2(55.0, 30.0), [5, 1], true),
            (press, [2, 1], true),
        ] {
            let mut pointer = selection_pointer(viewport, position);
            pointer.rectangle = rectangular;
            assert!(drag.refresh(&mut terminal, &mut gesture, position, pointer, now));
            assert_eq!(
                terminal.screen().selection,
                Some(vt::Selection {
                    start: anchor,
                    end: vt::GridPoint {
                        row: anchor.row,
                        col: viewport[0] as usize
                    },
                    rectangular,
                })
            );
            assert!(drag.deadline.is_none());
        }
        gesture.deinit(&mut terminal);
    }

    #[test]
    fn stationary_pointer_follows_scrolled_content_for_every_selection_mode() {
        use vt::selection_gesture::Behavior;
        for (behavior, rectangular) in [
            (Behavior::Cell, false),
            (Behavior::Cell, true),
            (Behavior::Word, false),
            (Behavior::Line, false),
        ] {
            let mut terminal = vt::Terminal::new(20, 3, 100);
            terminal.feed(b"zero one\r\ntwo three\r\nfour five\r\nsix seven\r\neight nine");
            let position = egui::pos2(25.0, 30.0);
            let (mut drag, mut gesture) =
                begin_selection_drag(&mut terminal, [2, 1], position, behavior);
            let anchor = gesture.anchor(&terminal).unwrap();
            for offset in [2, 1, 0] {
                let previous = terminal.screen().viewport_offset;
                terminal
                    .screen_mut()
                    .scroll_viewport(offset - previous as isize);
                let mut pointer = selection_pointer([2, 1], position);
                pointer.rectangle = rectangular;
                assert!(drag.refresh(
                    &mut terminal,
                    &mut gesture,
                    position,
                    pointer,
                    Instant::now(),
                ));
                let selection = terminal.screen().selection.unwrap();
                let row = terminal.screen().viewport().nth(1).unwrap().id;
                assert!(selection.start.row == row || selection.end.row == row);
                assert!(selection.start.row == anchor.row || selection.end.row == anchor.row);
                assert_eq!(selection.rectangular, rectangular);
                assert!(!terminal.screen().selection_text().unwrap().is_empty());
            }
            gesture.deinit(&mut terminal);
        }
    }

    #[test]
    fn edge_selection_ticks_without_motion_and_stops_at_scroll_limits() {
        let mut terminal = vt::Terminal::new(20, 3, 100);
        terminal.feed(b"zero\r\none\r\ntwo\r\nthree\r\nfour\r\nfive");
        let (mut drag, mut gesture) = begin_selection_drag(
            &mut terminal,
            [2, 1],
            egui::pos2(25.0, 30.0),
            vt::selection_gesture::Behavior::Cell,
        );
        let anchor = gesture.anchor(&terminal).unwrap();
        let now = Instant::now();
        let top = egui::pos2(25.0, 0.0);
        let refresh_top = |drag: &mut SelectionDrag,
                           terminal: &mut vt::Terminal,
                           gesture: &mut vt::selection_gesture::SelectionGesture,
                           time| {
            assert!(drag.refresh(terminal, gesture, top, selection_pointer([2, 0], top), time));
        };
        refresh_top(&mut drag, &mut terminal, &mut gesture, now);
        assert_eq!(drag.deadline, Some(now + Duration::from_millis(15)));
        refresh_top(
            &mut drag,
            &mut terminal,
            &mut gesture,
            now + Duration::from_millis(10),
        );
        assert_eq!(drag.deadline, Some(now + Duration::from_millis(15)));
        assert_eq!(terminal.screen().viewport_offset, 0);
        drag.deadline = Some(now + Duration::from_secs(1));
        refresh_top(
            &mut drag,
            &mut terminal,
            &mut gesture,
            now + Duration::from_millis(10),
        );
        assert_eq!(drag.deadline, Some(now + Duration::from_millis(25)));
        // A late wake scrolls once, without a burst of catch-up ticks.
        refresh_top(
            &mut drag,
            &mut terminal,
            &mut gesture,
            now + Duration::from_millis(80),
        );
        assert_eq!(terminal.screen().viewport_offset, 1);
        assert_eq!(drag.deadline, Some(now + Duration::from_millis(95)));
        assert_eq!(terminal.screen().selection.unwrap().start, anchor);
        assert_eq!(
            terminal.screen().selection.unwrap().end.row,
            terminal.screen().viewport().next().unwrap().id
        );
        while let Some(deadline) = drag.deadline {
            refresh_top(&mut drag, &mut terminal, &mut gesture, deadline);
        }
        assert_eq!(
            terminal.screen().viewport_offset,
            terminal.screen().history_len()
        );

        let bottom = egui::pos2(25.0, 60.0);
        let mut time = now + Duration::from_secs(1);
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            bottom,
            selection_pointer([2, 2], bottom),
            time
        ));
        assert!(drag.deadline.is_some());
        while let Some(deadline) = drag.deadline {
            time = deadline;
            assert!(drag.refresh(
                &mut terminal,
                &mut gesture,
                bottom,
                selection_pointer([2, 2], bottom),
                time
            ));
        }
        assert_eq!(terminal.screen().viewport_offset, 0);
        refresh_top(&mut drag, &mut terminal, &mut gesture, time);
        assert!(drag.deadline.is_some());
        // Moving inside cancels a pending tick, even when it is already due.
        let inside = egui::pos2(25.0, 30.0);
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            inside,
            selection_pointer([2, 1], inside),
            time + Duration::from_secs(1)
        ));
        assert!(drag.deadline.is_none());
        assert_eq!(terminal.screen().viewport_offset, 0);
        gesture.deinit(&mut terminal);
    }

    #[test]
    fn edge_selection_rearms_when_output_makes_history_available() {
        let mut terminal = vt::Terminal::new(20, 3, 100);
        terminal.feed(b"zero\r\none\r\ntwo");
        let position = egui::pos2(25.0, 30.0);
        let (mut drag, mut gesture) = begin_selection_drag(
            &mut terminal,
            [2, 1],
            position,
            vt::selection_gesture::Behavior::Cell,
        );
        let now = Instant::now();
        let top = egui::pos2(25.0, 0.0);
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            top,
            selection_pointer([2, 0], top),
            now
        ));
        assert!(drag.deadline.is_none());
        terminal.feed(b"\r\nthree");
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            top,
            selection_pointer([2, 0], top),
            now
        ));
        assert_eq!(drag.deadline, Some(now + Duration::from_millis(15)));
        terminal.reset();
        assert!(!drag.refresh(
            &mut terminal,
            &mut gesture,
            top,
            selection_pointer([2, 0], top),
            now,
        ));
        assert!(drag.deadline.is_none());
        assert!(!gesture.has_anchor());
    }

    #[test]
    fn selection_drag_tracks_reflowed_anchor_and_replaces_deleted_endpoint() {
        let mut terminal = vt::Terminal::new(20, 3, 100);
        terminal.feed(b"anchor long line\r\nselected endpoint\r\nreplacement row");
        let (mut drag, mut gesture) = begin_selection_drag(
            &mut terminal,
            [12, 0],
            egui::pos2(125.0, 10.0),
            vt::selection_gesture::Behavior::Cell,
        );
        let now = Instant::now();
        let position = egui::pos2(25.0, 30.0);
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            position,
            selection_pointer([2, 1], position),
            now,
        ));
        let original = terminal.screen().selection.unwrap();
        terminal.feed(b"\x1b[2;1H\x1b[M");
        assert!(terminal.screen().row_by_id(original.end.row).is_none());
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            position,
            selection_pointer([2, 1], position),
            now,
        ));
        let replaced = terminal.screen().selection.unwrap();
        assert_eq!(replaced.start, original.start);
        assert_ne!(replaced.end, original.end);

        terminal.resize(10, 4);
        let mut pointer = selection_pointer([2, 1], position);
        pointer.geometry.columns = 10;
        pointer.geometry.screen_height = 80;
        assert!(drag.refresh(&mut terminal, &mut gesture, position, pointer, now));
        let reflowed = gesture.anchor(&terminal).unwrap();
        assert_eq!(reflowed.col, 2);
        assert_ne!(reflowed, original.start);
        assert_eq!(terminal.screen().selection.unwrap().start, reflowed);
        gesture.deinit(&mut terminal);
    }

    #[test]
    fn stationary_word_drag_refreshes_changed_content_and_cancels_invalid_anchor() {
        let mut terminal = vt::Terminal::new(20, 3, 100);
        terminal.feed(b"alpha beta tail");
        let (mut drag, mut gesture) = begin_selection_drag(
            &mut terminal,
            [1, 0],
            egui::pos2(15.0, 10.0),
            vt::selection_gesture::Behavior::Word,
        );
        let now = Instant::now();
        let position = egui::pos2(75.0, 10.0);
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            position,
            selection_pointer([7, 0], position),
            now
        ));
        assert_eq!(
            terminal.screen().selection_text().as_deref(),
            Some("alpha beta")
        );
        let point = drag.point;
        terminal.feed(b"\x1b[1;11Hx");
        assert!(drag.refresh(
            &mut terminal,
            &mut gesture,
            position,
            selection_pointer([7, 0], position),
            now
        ));
        assert_eq!(drag.point, point);
        assert_eq!(
            terminal.screen().selection_text().as_deref(),
            Some("alpha betaxtail")
        );
        terminal.reset();
        assert!(!drag.refresh(
            &mut terminal,
            &mut gesture,
            position,
            selection_pointer([7, 0], position),
            now
        ));
        assert!(drag.deadline.is_none());
        assert!(!gesture.has_anchor());
        assert!(terminal.screen().selection.is_none());
    }

    #[test]
    fn double_click_selects_words_paths_and_links_across_wraps() {
        use vt::selection_gesture::{DEFAULT_BEHAVIORS, Press, SelectionGesture};
        for (cols, text, row, col, expected) in [
            (60, "alpha beta gamma", 0, 7, "beta"),
            (
                60,
                "see /tmp/rustty-app/src/input.rs now",
                0,
                17,
                "/tmp/rustty-app/src/input.rs",
            ),
            (
                12,
                "see /tmp/rustty-app/src/input.rs now",
                1,
                5,
                "/tmp/rustty-app/src/input.rs",
            ),
            (
                60,
                "https://example.org:8443/a-b?q=word#part tail",
                0,
                4,
                "https://example.org:8443/a-b?q=word#part",
            ),
            (
                12,
                "https://example.org:8443/a-b?q=word#part tail",
                2,
                3,
                "https://example.org:8443/a-b?q=word#part",
            ),
            (
                60,
                "\x1b]8;;https://example.org\x07click here你\x1b]8;;\x07 tail",
                0,
                11,
                "click here你",
            ),
            (60, "word你 tail", 0, 5, "word你"),
            (
                60,
                "\x1b]8;;https://example.org\x07\x1b]66;w=7;open link\x07\x1b]8;;\x07 tail",
                0,
                6,
                "open link",
            ),
        ] {
            let mut terminal = vt::Terminal::new(cols, 6, 100);
            terminal.feed(text.as_bytes());
            let point = terminal.screen().point(row, col).unwrap();
            let mut gesture = SelectionGesture::default();
            let mut links = vt::search::LinkMatcher::default();
            for time in [0, 100] {
                let selection = selection_press(
                    &mut terminal,
                    &mut gesture,
                    &mut links,
                    Press {
                        time: Some(time),
                        point,
                        xpos: col as f64 * 10.0,
                        ypos: row as f64 * 20.0,
                        max_distance: 10.0,
                        repeat_interval: 500,
                        word_boundaries: vt::selection::DEFAULT_WORD_BOUNDARIES,
                        behaviors: DEFAULT_BEHAVIORS,
                    },
                );
                terminal.screen_mut().selection = selection;
                // Repeated native positions and redraws must preserve the full
                // double-click link until actual dragging begins.
                let position = egui::pos2(col as f32 * 10.0, row as f32 * 20.0);
                let mut drag = SelectionDrag::new(point, position);
                assert!(drag.refresh(
                    &mut terminal,
                    &mut gesture,
                    position,
                    selection_pointer([col as u32, row as u32], position),
                    Instant::now(),
                ));
                gesture.release(&terminal, Some(point));
                assert_eq!(
                    terminal.screen().selection_text().as_deref(),
                    (time != 0).then_some(expected),
                    "{text:?} at ({row}, {col}) with {cols} columns",
                );
            }
            gesture.deinit(&mut terminal);
        }
    }

    #[test]
    fn pin_shortcuts_consume_key_tails_without_swallowing_the_next_digit() {
        let key = PhysicalKey::Code(KeyCode::Digit1);
        for (pin_navigation, ui_input) in [(true, false), (true, true), (false, true)] {
            // An earlier UI handler may already have recorded this press locally.
            let mut local = if pin_navigation {
                HashSet::from([key])
            } else {
                HashSet::new()
            };
            let mut global = HashSet::new();
            consume_shortcut_key(&mut local, &mut global, key, pin_navigation, ui_input);
            for (state, repeat) in [
                (ElementState::Pressed, true),
                (ElementState::Released, false),
            ] {
                let consumed = global_key_is_consumed(&mut global, key, state, repeat);
                assert_eq!(consumed, pin_navigation);
                assert!(consumed || key_is_consumed(&mut local, key, state, false));
            }
            assert!(!global_key_is_consumed(
                &mut global,
                key,
                ElementState::Pressed,
                false,
            ));
            assert!(!key_is_consumed(
                &mut local,
                key,
                ElementState::Pressed,
                false,
            ));
        }
    }

    #[test]
    fn consumed_zoom_key_waits_for_release_without_consuming_other_terminal_keys() {
        let zoom = PhysicalKey::Code(KeyCode::KeyF);
        let terminal_key = PhysicalKey::Code(KeyCode::KeyA);
        let mut local = HashSet::new();
        let mut global = HashSet::new();
        for _ in 0..2 {
            assert!(!key_is_consumed(
                &mut local,
                zoom,
                ElementState::Pressed,
                false
            ));
            consume_shortcut_key(&mut local, &mut global, zoom, false, true);
            for _ in 0..3 {
                assert!(key_is_consumed(
                    &mut local,
                    zoom,
                    ElementState::Pressed,
                    false
                ));
                assert!(!key_is_consumed(
                    &mut local,
                    terminal_key,
                    ElementState::Pressed,
                    false
                ));
            }
            assert!(!key_is_consumed(
                &mut local,
                terminal_key,
                ElementState::Released,
                false
            ));
            assert!(key_is_consumed(
                &mut local,
                zoom,
                ElementState::Released,
                false
            ));
            assert!(local.is_empty());
            assert!(global.is_empty());
        }
        consume_shortcut_key(&mut local, &mut global, zoom, false, false);
        assert!(!key_is_consumed(
            &mut local,
            zoom,
            ElementState::Pressed,
            false
        ));
        assert!(!key_is_consumed(
            &mut local,
            zoom,
            ElementState::Released,
            false
        ));
    }

    #[test]
    fn rebuilding_global_hotkeys_consumes_orphan_events_and_clears_stale_keys() {
        let key = PhysicalKey::Code(KeyCode::F20);
        let other = PhysicalKey::Code(KeyCode::KeyA);
        let mut consumed = HashSet::from([key]);
        for (physical, state, repeat, expected) in [
            (other, ElementState::Pressed, false, false),
            (key, ElementState::Pressed, true, true),
            (key, ElementState::Pressed, true, true),
            (key, ElementState::Released, false, true),
            (key, ElementState::Released, false, false),
        ] {
            assert_eq!(
                global_key_is_consumed(&mut consumed, physical, state, repeat),
                expected
            );
        }
        assert!(consumed.is_empty());

        // Carbon consumed the previous release, then the binding was removed.
        // The next ordinary press, its repeats, and its release must all work.
        consumed.insert(key);
        for (state, repeat) in [
            (ElementState::Pressed, false),
            (ElementState::Pressed, true),
            (ElementState::Released, false),
        ] {
            assert!(!global_key_is_consumed(&mut consumed, key, state, repeat));
        }
        assert!(consumed.is_empty());
    }

    #[test]
    fn dismissing_ui_consumes_held_key_repeats_and_releases_before_terminal_input_resumes() {
        let mut terminal = vt::Terminal::new(20, 2, 0);
        terminal.feed(b"\x1b[>11u");
        for (physical, key) in [
            (KeyCode::Escape, vt::Key::Escape),
            (KeyCode::BracketLeft, vt::Key::Char('[')),
            (KeyCode::Enter, vt::Key::Enter),
            (KeyCode::Space, vt::Key::Char(' ')),
        ] {
            let mut consumed = HashSet::new();
            assert!(key_is_consumed(
                &mut consumed,
                physical.into(),
                ElementState::Pressed,
                true
            ));
            // Escape dismisses a dialog; Enter/Space activates its focused button.
            // That frame closes the UI before the next native keyboard event.
            for action in [vt::KeyAction::Repeat, vt::KeyAction::Release] {
                let mut event = vt::KeyEvent::new(key);
                event.action = action;
                let state = if action == vt::KeyAction::Release {
                    ElementState::Released
                } else {
                    ElementState::Pressed
                };
                // Kitty would report these orphan events if they reached the encoder.
                assert!(!terminal.encode_key(&event).is_empty());
                assert!(key_is_consumed(
                    &mut consumed,
                    physical.into(),
                    state,
                    false
                ));
            }
            assert!(consumed.is_empty());
            assert!(!key_is_consumed(
                &mut consumed,
                physical.into(),
                ElementState::Pressed,
                false
            ));
            assert!(!terminal.encode_key(&vt::KeyEvent::new(key)).is_empty());
        }
        // The shortcut that opened an editor stays consumed after the editor closes.
        let mut consumed = HashSet::from([PhysicalKey::Code(KeyCode::KeyV)]);
        assert!(key_is_consumed(
            &mut consumed,
            KeyCode::KeyV.into(),
            ElementState::Pressed,
            false
        ));
        assert!(!key_is_consumed(
            &mut consumed,
            KeyCode::KeyA.into(),
            ElementState::Pressed,
            false
        ));
        assert!(key_is_consumed(
            &mut consumed,
            KeyCode::KeyV.into(),
            ElementState::Released,
            false
        ));
        assert!(consumed.is_empty());
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Editor {
        Terminal,
        Search,
        Palette,
        TabTitle,
    }

    #[test]
    fn find_shortcuts_keep_navigation_available_without_stealing_editor_commands() {
        let config = config::Config::default();
        let (navigation, editing) = if cfg!(target_os = "windows") {
            (
                [
                    "ctrl+shift+f",
                    "f3",
                    "shift+f3",
                    "escape",
                    "alt+arrow_left",
                    "ctrl+tab",
                ],
                [
                    "ctrl+shift+a",
                    "ctrl+shift+c",
                    "ctrl+shift+v",
                    "ctrl+shift+z",
                ],
            )
        } else {
            (
                [
                    "super+f",
                    "super+g",
                    "super+shift+g",
                    "escape",
                    "super+alt+arrow_left",
                    "ctrl+tab",
                ],
                ["super+a", "super+c", "super+v", "super+z"],
            )
        };
        for trigger in navigation {
            let binding = config
                .binding(&config::KeyTrigger::parse(trigger).unwrap())
                .unwrap_or_else(|| panic!("missing default binding for {trigger}"));
            assert!(binding.actions.iter().all(search_shortcut), "{trigger}");
        }
        for trigger in editing {
            let binding = config
                .binding(&config::KeyTrigger::parse(trigger).unwrap())
                .unwrap_or_else(|| panic!("missing default binding for {trigger}"));
            assert!(!binding.actions.iter().all(search_shortcut), "{trigger}");
        }
        assert!(!search_shortcut(&config::Action::Text(
            b"terminal input".to_vec()
        )));
        assert!(search_shortcut(&config::Action::ToggleOutliner));
        assert!(search_shortcut(&config::Action::TogglePin));
        for theme in [
            None,
            Some(config::WindowTheme::System),
            Some(config::WindowTheme::Light),
            Some(config::WindowTheme::Dark),
        ] {
            assert!(search_shortcut(&config::Action::SetWindowTheme(theme)));
        }
        assert!(search_shortcut(&config::Action::GotoPin(1)));
    }

    #[derive(Default)]
    struct InputFrame {
        context: egui::Context,
        text: String,
        search: crate::search::Search,
        search_focus_pending: bool,
        popup_open: bool,
        window_unfocused: bool,
        time: f64,
    }

    impl InputFrame {
        fn cursor_rect() -> egui::Rect {
            egui::Rect::from_min_size(egui::pos2(60.0, 100.0), egui::vec2(8.0, 16.0))
        }

        fn draw(
            &mut self,
            editor: Editor,
            focus_editor: bool,
            events: Vec<egui::Event>,
        ) -> egui::PlatformOutput {
            self.time += 0.1;
            let mut raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                focused: !self.window_unfocused,
                time: Some(self.time),
                events,
                ..Default::default()
            };
            let input_panel = matches!(editor, Editor::Search | Editor::Palette);
            if editor == Editor::Search {
                self.search.query = std::mem::take(&mut self.text);
                self.search_focus_pending |= focus_editor;
            }
            filter_egui_events(&mut raw, input_panel || self.popup_open);
            let mut output = self.context.run_ui(raw, |root| {
                egui::Panel::top("tabs").show(root, |ui| {
                    let tab = ui.button("Terminal");
                    if editor == Editor::TabTitle {
                        egui::Popup::open_id(&self.context, egui::Popup::default_response_id(&tab));
                    } else {
                        egui::Popup::close_all(&self.context);
                    }
                    egui::Popup::context_menu(&tab)
                        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                        .at_position(egui::pos2(10.0, 35.0))
                        .show(|ui| {
                            text_edit(ui, &mut self.text, egui::Id::new("title"), focus_editor);
                        });
                });
                self.popup_open = egui::Popup::is_any_open(&self.context);
                if editor == Editor::Search {
                    self.search.show(
                        root,
                        1,
                        egui::Rect::from_min_size(egui::pos2(0.0, 40.0), egui::vec2(600.0, 360.0)),
                        true,
                        &mut self.search_focus_pending,
                        &config::Config::default(),
                    );
                }
                egui::CentralPanel::default().show(root, |ui| {
                    let response = ui.interact(
                        ui.max_rect(),
                        egui::Id::new("terminal"),
                        egui::Sense::click_and_drag(),
                    );
                    terminal_input(
                        &response,
                        Some(Self::cursor_rect()),
                        input_panel || self.popup_open,
                    );
                });
                if editor == Editor::Palette {
                    egui::Window::new("Command palette").show(&self.context, |ui| {
                        text_edit(ui, &mut self.text, egui::Id::new("palette"), focus_editor);
                    });
                }
            });
            output.textures_delta.clear();
            if editor == Editor::Search {
                self.text = std::mem::take(&mut self.search.query);
                // Complete the Area's initial sizing frame before inspecting its editor output.
                if self.search_focus_pending {
                    return self.draw(editor, false, vec![]);
                }
            }
            output.platform_output
        }
    }

    #[test]
    fn terminal_ime_survives_window_focus_changes_without_interrupting_composition() {
        let mut frame = InputFrame::default();
        frame.draw(Editor::Terminal, false, vec![]);
        for focused in [false, false, true] {
            frame.window_unfocused = !focused;
            let ime = frame
                .draw(
                    Editor::Terminal,
                    false,
                    vec![egui::Event::WindowFocused(focused)],
                )
                .ime
                .expect("the terminal must remain available to the character picker");
            assert_eq!(ime.rect, InputFrame::cursor_rect());
            assert!(!ime.should_interrupt_composition);
        }
    }

    #[test]
    fn ime_follows_terminal_search_terminal_without_interrupting_idle_composition() {
        let mut frame = InputFrame::default();
        let first = frame.draw(Editor::Terminal, false, vec![]).ime.unwrap();
        assert_eq!(first.rect, InputFrame::cursor_rect());
        assert_eq!(first.cursor_rect, first.rect);
        let idle = frame.draw(Editor::Terminal, false, vec![]).ime.unwrap();
        assert!(!idle.should_interrupt_composition);

        let search = frame.draw(Editor::Search, true, vec![]).ime.unwrap();
        assert_ne!(search.rect, first.rect);
        assert!(frame.context.text_edit_focused());
        frame.draw(
            Editor::Search,
            false,
            vec![egui::Event::Text("find ".into())],
        );
        frame.draw(
            Editor::Search,
            false,
            vec![egui::Event::Ime(egui::ImeEvent::Preedit {
                text: "仮".into(),
                active_range_chars: Some(0..1),
            })],
        );
        frame.draw(
            Editor::Search,
            false,
            vec![egui::Event::Ime(egui::ImeEvent::Commit("名".into()))],
        );
        assert_eq!(frame.text, "find 名");

        let terminal = frame.draw(Editor::Terminal, false, vec![]).ime.unwrap();
        assert_eq!(terminal.rect, first.rect);
        assert!(!frame.context.text_edit_focused());
        let idle = frame
            .draw(
                Editor::Terminal,
                false,
                vec![
                    egui::Event::Text("shell".into()),
                    egui::Event::Ime(egui::ImeEvent::Commit("字".into())),
                ],
            )
            .ime
            .unwrap();
        assert!(!idle.should_interrupt_composition);
        assert!(frame.context.input(|input| input.events.is_empty()));
        assert_eq!(frame.text, "find 名");
    }

    #[test]
    fn tab_title_popup_keeps_keyboard_and_ime_input_until_it_closes() {
        let mut frame = InputFrame::default();
        frame.draw(Editor::Terminal, false, vec![]);
        frame.draw(Editor::TabTitle, false, vec![]);
        frame.draw(Editor::TabTitle, true, vec![]);
        assert!(frame.popup_open);
        let editor = frame
            .draw(
                Editor::TabTitle,
                false,
                vec![egui::Event::Text("work ".into())],
            )
            .ime
            .unwrap();
        assert_ne!(editor.rect, InputFrame::cursor_rect());
        assert!(frame.context.text_edit_focused());
        frame.draw(
            Editor::TabTitle,
            false,
            vec![egui::Event::Ime(egui::ImeEvent::Commit("日誌".into()))],
        );
        assert_eq!(frame.text, "work 日誌");
        let terminal = frame.draw(Editor::Terminal, false, vec![]).ime.unwrap();
        assert!(!frame.popup_open);
        assert_eq!(terminal.rect, InputFrame::cursor_rect());

        frame.draw(Editor::TabTitle, true, vec![]);
        frame.draw(Editor::TabTitle, true, vec![]);
        assert!(frame.popup_open);
        frame.draw(
            Editor::TabTitle,
            false,
            vec![egui::Event::Key {
                key: egui::Key::OpenBracket,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::CTRL,
            }],
        );
        assert!(!frame.popup_open);
        assert_eq!(frame.text, "work 日誌");
    }

    #[test]
    fn palette_focus_survives_its_initial_sizing_pass() {
        let mut frame = InputFrame::default();
        frame.draw(Editor::Terminal, false, vec![]);
        let mut focus_pending = true;
        let mut ime = None;
        for _ in 0..3 {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(600.0, 400.0),
                )),
                focused: true,
                ..Default::default()
            };
            let mut output = frame.context.run_ui(raw, |_| {
                egui::Window::new("Command palette").show(&frame.context, |ui| {
                    let focus = !ui.is_sizing_pass() && std::mem::take(&mut focus_pending);
                    text_edit(ui, &mut frame.text, egui::Id::new("palette"), focus);
                });
            });
            ime = output.platform_output.ime;
            output.textures_delta.clear();
        }
        assert!(!focus_pending);
        assert!(frame.context.text_edit_focused());
        assert!(ime.is_some());
    }

    #[test]
    fn native_edit_actions_reach_the_focused_editor_and_leave_terminal_routing_intact() {
        for editor in [Editor::Search, Editor::Palette, Editor::TabTitle] {
            let mut frame = InputFrame::default();
            frame.draw(Editor::Terminal, false, vec![]);
            frame.draw(editor, false, vec![]);
            frame.draw(editor, true, vec![]);
            frame.draw(editor, false, vec![egui::Event::Text("work 日誌".into())]);
            assert_eq!(frame.text, "work 日誌", "{editor:?}");

            let mut raw = egui::RawInput::default();
            assert!(edit_menu_action(
                &mut raw,
                &config::Action::SelectAll,
                true,
                None
            ));
            frame.draw(editor, false, raw.events);
            assert!(!frame.context.input(|input| input.key_down(egui::Key::A)));

            let mut raw = egui::RawInput::default();
            assert!(edit_menu_action(
                &mut raw,
                &config::Action::CopyToClipboard,
                true,
                None
            ));
            let output = frame.draw(editor, false, raw.events);
            assert!(
                output
                    .commands
                    .contains(&egui::OutputCommand::CopyText("work 日誌".into()))
            );

            // Let egui establish an undo point before replacing the selection.
            frame.time += 2.0;
            frame.draw(editor, false, vec![]);

            let mut raw = egui::RawInput::default();
            assert!(edit_menu_action(
                &mut raw,
                &config::Action::PasteFromClipboard,
                true,
                Some("replacement".into()),
            ));
            frame.draw(editor, false, raw.events);
            assert_eq!(frame.text, "replacement", "{editor:?}");

            for (action, expected) in [
                (config::Action::Undo, "work 日誌"),
                (config::Action::Redo, "replacement"),
            ] {
                let mut raw = egui::RawInput::default();
                assert!(edit_menu_action(&mut raw, &action, true, None));
                frame.draw(editor, false, raw.events);
                assert_eq!(frame.text, expected, "{editor:?} {action:?}");
                assert!(!frame.context.input(|input| input.key_down(egui::Key::Z)));
            }

            // Another window's focused editor must not redirect terminal actions.
            assert!(frame.context.text_edit_focused());
            for action in [
                config::Action::CopyToClipboard,
                config::Action::PasteFromClipboard,
                config::Action::SelectAll,
                config::Action::Undo,
                config::Action::Redo,
            ] {
                let mut raw = egui::RawInput::default();
                assert!(!edit_menu_action(
                    &mut raw,
                    &action,
                    false,
                    Some("terminal".into())
                ));
                assert!(raw.events.is_empty());
            }
        }
        let mut raw = egui::RawInput::default();
        assert!(edit_menu_action(
            &mut raw,
            &config::Action::PasteFromClipboard,
            true,
            None
        ));
        assert!(raw.events.is_empty());
        assert!(!edit_menu_action(
            &mut raw,
            &config::Action::NewTab,
            true,
            None
        ));
    }

    #[test]
    fn spacebar_reaches_legacy_and_kitty_terminal_encoders() {
        let key = terminal_named_key(NamedKey::Space).expect("spacebar is printable input");
        let mut event = vt::KeyEvent::new(key);
        let mut terminal = vt::Terminal::new(20, 2, 0);
        assert_eq!(terminal.encode_key(&event), b" ");
        event.action = vt::KeyAction::Repeat;
        assert_eq!(terminal.encode_key(&event), b" ");
        event.action = vt::KeyAction::Release;
        assert!(terminal.encode_key(&event).is_empty());
        event.action = vt::KeyAction::Press;
        event.modifiers.control = true;
        assert_eq!(terminal.encode_key(&event), [0]);
        terminal.feed(b"\x1b[>1u");
        assert_eq!(terminal.encode_key(&event), b"\x1b[32;5u");
    }

    #[test]
    fn composed_text_obeys_keyboard_lock_in_legacy_and_kitty_modes() {
        for mode in [b"".as_slice(), b"\x1b[>31u"] {
            let mut terminal = vt::Terminal::new(20, 2, 0);
            terminal.feed(mode);
            let text = "日本語 e\u{301} ";
            assert_eq!(terminal_text(&terminal, text.into()), text.as_bytes());
            terminal.feed(b"\x1b[2h");
            assert!(terminal_text(&terminal, text.into()).is_empty());
            terminal.feed(b"\x1b[2l");
            assert_eq!(terminal_text(&terminal, text.into()), text.as_bytes());
        }
    }

    fn scrolled_terminal() -> vt::Terminal {
        let mut terminal = vt::Terminal::new(20, 3, 100);
        terminal.feed(b"1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n8\r\n9\r\n10\r\n");
        let screen = terminal.screen_mut();
        screen.viewport_offset = 5;
        let point = vt::GridPoint {
            row: screen.row(0).id,
            col: 0,
        };
        screen.selection = Some(vt::Selection {
            start: point,
            end: point,
            rectangular: false,
        });
        terminal
    }

    #[test]
    fn modifier_keys_preserve_scrollback_and_selection() {
        for flags in [0, 5, 7, 11] {
            for key in [
                vt::Key::Shift,
                vt::Key::ShiftRight,
                vt::Key::Control,
                vt::Key::ControlRight,
                vt::Key::Alt,
                vt::Key::AltRight,
                vt::Key::Super,
                vt::Key::SuperRight,
            ] {
                for action in [
                    vt::KeyAction::Press,
                    vt::KeyAction::Repeat,
                    vt::KeyAction::Release,
                ] {
                    let mut terminal = scrolled_terminal();
                    terminal.feed(format!("\x1b[>{flags}u").as_bytes());
                    let selection = terminal.screen().selection;
                    let mut event = vt::KeyEvent::new(key);
                    event.action = action;
                    let options = vt::KeyEncodeOptions::default();
                    let expected = terminal.encode_key_with_options(&event, options);
                    let bytes = encode_terminal_key(&mut terminal, &event, options);
                    assert_eq!(bytes, expected, "{flags} {key:?} {action:?}");
                    assert_eq!(bytes.is_empty(), flags != 11);
                    assert_eq!(
                        terminal.screen().viewport_offset,
                        5,
                        "{flags} {key:?} {action:?}"
                    );
                    assert_eq!(terminal.screen().selection, selection);
                }
            }
        }
    }

    #[test]
    fn only_encoded_key_presses_reset_scrollback_and_selection() {
        for flags in [0, 5, 7, 11] {
            for locked in [false, true] {
                for (action, typing) in [
                    (vt::KeyAction::Press, true),
                    (vt::KeyAction::Repeat, true),
                    (vt::KeyAction::Release, false),
                ] {
                    let mut terminal = scrolled_terminal();
                    terminal.feed(format!("\x1b[>{flags}u").as_bytes());
                    if locked {
                        terminal.feed(b"\x1b[2h");
                    }
                    let selection = terminal.screen().selection;
                    let mut event = vt::KeyEvent::new(vt::Key::Char('x'));
                    event.action = action;
                    let options = vt::KeyEncodeOptions::default();
                    let expected = terminal.encode_key_with_options(&event, options);
                    let bytes = encode_terminal_key(&mut terminal, &event, options);
                    assert_eq!(bytes, expected, "{flags} {locked} {action:?}");
                    if locked {
                        assert!(bytes.is_empty());
                    } else if typing || flags == 11 {
                        assert!(!bytes.is_empty());
                    }
                    let screen = terminal.screen();
                    if typing && !locked {
                        assert_eq!(screen.viewport_offset, 0);
                        assert_eq!(screen.selection, None);
                    } else {
                        assert_eq!(screen.viewport_offset, 5, "{flags} {locked} {action:?}");
                        assert_eq!(screen.selection, selection);
                    }
                }
            }
        }
    }

    #[test]
    fn named_keys_and_right_modifiers_keep_their_terminal_identity() {
        let unknown = PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified);
        let mut terminal = vt::Terminal::new(20, 2, 0);
        for (named, expected, encoded) in [
            (NamedKey::Help, vt::Key::Help, b"\x1b[28~".as_slice()),
            (NamedKey::ContextMenu, vt::Key::ContextMenu, b"\x1b[29~"),
        ] {
            let key = terminal_key_code(&Key::Named(named), unknown, KeyLocation::Standard);
            assert_eq!(key, expected);
            assert_eq!(terminal.encode_key(&vt::KeyEvent::new(key)), encoded);
        }
        terminal.feed(b"\x1b[>11u");
        for (named, location, physical, expected, code) in [
            (
                NamedKey::Shift,
                KeyLocation::Right,
                KeyCode::ShiftRight,
                vt::Key::ShiftRight,
                57447,
            ),
            (
                NamedKey::Control,
                KeyLocation::Right,
                KeyCode::ControlRight,
                vt::Key::ControlRight,
                57448,
            ),
            (
                NamedKey::Alt,
                KeyLocation::Right,
                KeyCode::AltRight,
                vt::Key::AltRight,
                57449,
            ),
            (
                NamedKey::Super,
                KeyLocation::Right,
                KeyCode::SuperRight,
                vt::Key::SuperRight,
                57450,
            ),
            (
                NamedKey::CapsLock,
                KeyLocation::Standard,
                KeyCode::CapsLock,
                vt::Key::CapsLock,
                57358,
            ),
            (
                NamedKey::ScrollLock,
                KeyLocation::Standard,
                KeyCode::ScrollLock,
                vt::Key::ScrollLock,
                57359,
            ),
            (
                NamedKey::NumLock,
                KeyLocation::Numpad,
                KeyCode::NumLock,
                vt::Key::NumLock,
                57360,
            ),
            (
                NamedKey::PrintScreen,
                KeyLocation::Standard,
                KeyCode::PrintScreen,
                vt::Key::PrintScreen,
                57361,
            ),
            (
                NamedKey::Pause,
                KeyLocation::Standard,
                KeyCode::Pause,
                vt::Key::Pause,
                57362,
            ),
        ] {
            let key = terminal_key_code(&Key::Named(named), physical.into(), location);
            assert_eq!(key, expected);
            assert_eq!(
                terminal_key_code(&Key::Named(named), unknown, location),
                expected
            );
            let mut event = vt::KeyEvent::new(key);
            assert_eq!(
                terminal.encode_key(&event),
                format!("\x1b[{code}u").as_bytes()
            );
            event.action = vt::KeyAction::Release;
            assert_eq!(
                terminal.encode_key(&event),
                format!("\x1b[{code};1:3u").as_bytes()
            );
        }
    }

    #[test]
    fn numpad_navigation_and_extra_keys_survive_physical_digit_mapping() {
        let mut terminal = vt::Terminal::new(20, 2, 0);
        terminal.feed(b"\x1b[>8u");
        for (named, physical, code) in [
            (NamedKey::ArrowLeft, KeyCode::Numpad4, 57417),
            (NamedKey::ArrowRight, KeyCode::Numpad6, 57418),
            (NamedKey::ArrowUp, KeyCode::Numpad8, 57419),
            (NamedKey::ArrowDown, KeyCode::Numpad2, 57420),
            (NamedKey::PageUp, KeyCode::Numpad9, 57421),
            (NamedKey::PageDown, KeyCode::Numpad3, 57422),
            (NamedKey::Home, KeyCode::Numpad7, 57423),
            (NamedKey::End, KeyCode::Numpad1, 57424),
            (NamedKey::Insert, KeyCode::Numpad0, 57425),
            (NamedKey::Delete, KeyCode::NumpadDecimal, 57426),
            (NamedKey::Clear, KeyCode::Numpad5, 57427),
        ] {
            let key = terminal_key_code(&Key::Named(named), physical.into(), KeyLocation::Numpad);
            assert_eq!(
                terminal.encode_key(&vt::KeyEvent::new(key)),
                format!("\x1b[{code}u").as_bytes()
            );
        }
        for (logical, physical, expected) in [
            (
                Key::Character("5".into()),
                KeyCode::Numpad5,
                vt::Key::Keypad(5),
            ),
            (
                Key::Character("=".into()),
                KeyCode::NumpadEqual,
                vt::Key::KeypadEqual,
            ),
            (
                Key::Character(",".into()),
                KeyCode::NumpadComma,
                vt::Key::KeypadSeparator,
            ),
            (
                Key::Named(NamedKey::Enter),
                KeyCode::NumpadEnter,
                vt::Key::KeypadEnter,
            ),
        ] {
            assert_eq!(
                terminal_key_code(&logical, physical.into(), KeyLocation::Numpad),
                expected
            );
        }
        let unknown = Key::Unidentified(winit::keyboard::NativeKey::Unidentified);
        let physical = PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified);
        let mut event =
            vt::KeyEvent::new(terminal_key_code(&unknown, physical, KeyLocation::Standard));
        assert_eq!(event.key, vt::Key::Unidentified);
        event.text = Some("é日誌".into());
        assert_eq!(terminal.encode_key(&event), "é日誌".as_bytes());
    }

    #[test]
    fn option_policy_uses_native_modifier_sides() {
        use ModifiersKeyState::{Pressed, Unknown};
        use config::OptionAsAlt::{False, Left, Right, True};
        for (left, right, expected) in [
            (Unknown, Unknown, [false, true, false, false]),
            (Pressed, Unknown, [false, true, true, false]),
            (Unknown, Pressed, [false, true, false, true]),
            (Pressed, Pressed, [false, true, true, true]),
        ] {
            assert_eq!(
                [False, True, Left, Right].map(|mode| option_as_alt(mode, left, right)),
                expected
            );
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn modifier_key_events_apply_before_winit_updates_modifier_state() {
        for (key, flag) in [
            (vt::Key::Shift, ModifiersState::SHIFT),
            (vt::Key::ShiftRight, ModifiersState::SHIFT),
            (vt::Key::Control, ModifiersState::CONTROL),
            (vt::Key::ControlRight, ModifiersState::CONTROL),
            (vt::Key::Alt, ModifiersState::ALT),
            (vt::Key::AltRight, ModifiersState::ALT),
            (vt::Key::Super, ModifiersState::SUPER),
            (vt::Key::SuperRight, ModifiersState::SUPER),
        ] {
            let other = ModifiersState::all() - flag;
            assert_eq!(
                key_modifiers(key, ElementState::Pressed, other.into()),
                ModifiersState::all()
            );
            assert_eq!(
                key_modifiers(key, ElementState::Released, ModifiersState::all().into()),
                other
            );
        }
        let held = ModifiersState::SHIFT | ModifiersState::ALT;
        assert_eq!(
            key_modifiers(vt::Key::Char('x'), ElementState::Released, held.into()),
            held
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shifted_control_keys_retain_modifiers_in_kitty_mode() {
        let options = vt::KeyEncodeOptions::default();
        for (named, text, code) in [
            (NamedKey::Tab, "\t", 9),
            (NamedKey::Enter, "\r", 13),
            (NamedKey::Backspace, "\u{8}", 127),
        ] {
            let unmodified = Key::Named(named);
            let text = terminal_key_text(Some(text));
            let mut event = vt::KeyEvent::new(terminal_named_key(named).unwrap());
            event.text = text.map(str::to_owned);
            event.modifiers = terminal_modifiers(ModifiersState::SHIFT);
            event.consumed_modifiers =
                consumed_modifiers(&unmodified, text, ModifiersState::SHIFT, options);
            let mut terminal = vt::Terminal::new(20, 2, 0);
            if named == NamedKey::Tab {
                assert_eq!(terminal.encode_key(&event), b"\x1b[Z");
            }
            terminal.feed(b"\x1b[>1u");
            assert_eq!(
                terminal.encode_key_with_options(&event, options),
                format!("\x1b[{code};2u").as_bytes(),
                "{named:?} must retain Shift instead of producing an unmodified key"
            );
        }
        // Shift still contributes to printable text, including space and Unicode.
        for (base, shifted) in [('a', "A"), (' ', " "), ('é', "É")] {
            let text = terminal_key_text(Some(shifted));
            let mut event = vt::KeyEvent::new(vt::Key::Char(base));
            event.text = text.map(str::to_owned);
            event.modifiers = terminal_modifiers(ModifiersState::SHIFT);
            event.consumed_modifiers = consumed_modifiers(
                &Key::Character(base.to_string().into()),
                text,
                ModifiersState::SHIFT,
                options,
            );
            let mut terminal = vt::Terminal::new(20, 2, 0);
            terminal.feed(b"\x1b[>1u");
            assert_eq!(terminal.encode_key(&event), shifted.as_bytes());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn option_translation_consumes_ascii_and_unicode_without_consuming_terminal_alt() {
        for (base, composed) in [('8', "{"), ('e', "é")] {
            for alt in [false, true] {
                let options = vt::KeyEncodeOptions {
                    macos_option_as_alt: alt,
                };
                let unmodified = Key::Character(base.to_string().into());
                // Winit's OptionAsAlt setting already chooses which text to produce.
                let text = if alt {
                    base.to_string()
                } else {
                    composed.into()
                };
                let mut event = vt::KeyEvent::new(vt::Key::Char(base));
                event.text = Some(text.clone());
                event.modifiers = terminal_modifiers(ModifiersState::ALT);
                event.consumed_modifiers =
                    consumed_modifiers(&unmodified, Some(&text), ModifiersState::ALT, options);
                assert_eq!(event.consumed_modifiers.alt, !alt);
                let mut terminal = vt::Terminal::new(20, 2, 0);
                assert_eq!(
                    terminal.encode_key_with_options(&event, options),
                    if alt {
                        format!("\x1b{base}")
                    } else {
                        text.clone()
                    }
                    .as_bytes()
                );
                terminal.feed(b"\x1b[>24u");
                let expected = if alt {
                    format!("\x1b[{};3u", base as u32)
                } else {
                    format!(
                        "\x1b[{};3;{}u",
                        base as u32,
                        text.chars().next().unwrap() as u32
                    )
                };
                assert_eq!(
                    terminal.encode_key_with_options(&event, options),
                    expected.as_bytes()
                );
            }
        }
        let consumed = consumed_modifiers(
            &Key::Named(NamedKey::Space),
            Some(" "),
            ModifiersState::SHIFT | ModifiersState::CONTROL | ModifiersState::SUPER,
            vt::KeyEncodeOptions::default(),
        );
        assert!(consumed.shift);
        assert!(!consumed.control && !consumed.super_key);
        assert_eq!(
            consumed_modifiers(
                &Key::Named(NamedKey::Space),
                None,
                ModifiersState::SHIFT | ModifiersState::ALT,
                vt::KeyEncodeOptions::default()
            ),
            vt::Modifiers::default()
        );
    }

    #[test]
    fn aliases_and_modifier_release_preserve_peek_chord() {
        assert_eq!(normalize_name("key_a"), "a");
        assert_eq!(physical_name(PhysicalKey::Code(KeyCode::KeyA)), "a");
        assert_eq!(normalize_name("backquote"), "`");
        let chord = config::Modifiers {
            control: true,
            super_key: true,
            ..Default::default()
        };
        assert!(chord_held(
            chord,
            config::Modifiers {
                shift: true,
                ..chord
            }
        ));
        assert!(!chord_held(
            chord,
            config::Modifiers {
                control: false,
                ..chord
            }
        ));
    }
}
