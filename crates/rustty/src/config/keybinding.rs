//! Ghostty-compatible keybinding syntax, independent of the window toolkit.

use super::parse_positive;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub super_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyTrigger {
    pub modifiers: Modifiers,
    /// A Unicode character or a Ghostty key name, such as `arrow_left`.
    pub key: String,
    pub physical: bool,
}

impl KeyTrigger {
    pub fn parse(input: &str) -> Result<Self, &'static str> {
        let (physical, input) = input
            .strip_prefix("physical:")
            .map_or((false, input), |s| (true, s));
        let mut modifiers = Modifiers::default();
        let mut key = None;
        // A trailing doubled plus is the literal plus key, not an empty token.
        let input = if input == "+" {
            key = Some("+".to_owned());
            ""
        } else if let Some(input) = input.strip_suffix("++") {
            key = Some("+".to_owned());
            input
        } else {
            input
        };
        if !input.is_empty() && input.split('+').any(str::is_empty) {
            return Err("empty key or modifier");
        }
        for part in input.split('+').filter(|s| !s.is_empty()) {
            let flag = match part {
                "shift" => Some(&mut modifiers.shift),
                "ctrl" | "control" => Some(&mut modifiers.control),
                "alt" | "opt" | "option" => Some(&mut modifiers.alt),
                "super" | "cmd" | "command" => Some(&mut modifiers.super_key),
                _ => None,
            };
            if let Some(flag) = flag {
                if *flag {
                    return Err("duplicate key modifier");
                }
                *flag = true;
            } else {
                if key.is_some() {
                    return Err("a trigger must contain exactly one key");
                }
                let normalized = match part {
                    "left" => "arrow_left",
                    "right" => "arrow_right",
                    "up" => "arrow_up",
                    "down" => "arrow_down",
                    "return" => "enter",
                    "esc" => "escape",
                    "plus" => "+",
                    "equal" => "=",
                    "minus" => "-",
                    "comma" => ",",
                    "period" => ".",
                    "slash" => "/",
                    "backslash" => "\\",
                    "semicolon" => ";",
                    "quote" => "'",
                    "bracket_left" => "[",
                    "bracket_right" => "]",
                    other => other,
                };
                if !valid_key(normalized) {
                    return Err("unknown key name");
                }
                key = Some(normalized.to_owned());
            }
        }
        Ok(Self {
            modifiers,
            key: key.ok_or("key is missing")?,
            physical,
        })
    }
}

fn valid_key(key: &str) -> bool {
    key.chars().count() == 1
        || matches!(
            key,
            "arrow_left"
                | "arrow_right"
                | "arrow_up"
                | "arrow_down"
                | "enter"
                | "escape"
                | "backspace"
                | "delete"
                | "tab"
                | "space"
                | "backquote"
                | "insert"
                | "home"
                | "end"
                | "page_up"
                | "page_down"
                | "caps_lock"
                | "num_lock"
                | "scroll_lock"
                | "print_screen"
                | "pause"
                | "copy"
                | "paste"
                | "cut"
                | "catch_all"
                | "kp_add"
                | "kp_subtract"
                | "kp_multiply"
                | "kp_divide"
                | "kp_decimal"
                | "kp_enter"
                | "kp_equal"
        )
        || key
            .strip_prefix('f')
            .is_some_and(|n| n.parse::<u8>().is_ok_and(|n| (1..=35).contains(&n)))
        || key
            .strip_prefix("digit_")
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
        || key
            .strip_prefix("key_")
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_lowercase())
        || key
            .strip_prefix("kp_")
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
    Previous,
    Next,
    QuadrantLeft,
    QuadrantRight,
    QuadrantUp,
    QuadrantDown,
}

impl Direction {
    pub fn parse(value: &str) -> Result<Self, &'static str> {
        match value {
            "left" => Ok(Self::Left),
            "right" => Ok(Self::Right),
            "up" | "top" => Ok(Self::Up),
            "down" | "bottom" => Ok(Self::Down),
            "previous" => Ok(Self::Previous),
            "next" => Ok(Self::Next),
            "quadrant_left" => Ok(Self::QuadrantLeft),
            "quadrant_right" => Ok(Self::QuadrantRight),
            "quadrant_up" => Ok(Self::QuadrantUp),
            "quadrant_down" => Ok(Self::QuadrantDown),
            _ => Err("invalid split direction"),
        }
    }

    fn cardinal(value: &str) -> Result<Self, &'static str> {
        match Self::parse(value)? {
            d @ (Self::Left | Self::Right | Self::Up | Self::Down) => Ok(d),
            _ => Err("a cardinal split direction is required"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamDeckAction {
    NeedsInput,
    Working,
    Done,
    Idle,
    Back,
    NextPage,
    Brightness,
    PullToFirst,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Ignore,
    Unbind,
    Text(Vec<u8>),
    NewWindow,
    NewTemporaryTmuxxWindow,
    NewPersistentTmuxxWindow,
    CopyWindowToTmuxx,
    ConnectTmuxx,
    NewTab,
    CloseSurface,
    CloseTab,
    CloseWindow,
    CloseAllWindows,
    Quit,
    NewSplit(Direction),
    NewFloatingPane,
    GotoSplit(Direction),
    ResizeSplit { direction: Direction, amount: u16 },
    EqualizeSplits,
    ToggleSplitZoom,
    ToggleQuadrantZoom,
    ToggleQuadRoot,
    ToggleQuickTerminal,
    ToggleFullscreen,
    ToggleBackgroundOpacity,
    ToggleCommandPalette,
    ToggleOutliner,
    TogglePin,
    GotoPin(usize),
    Themes,
    SetWindowTheme(Option<super::WindowTheme>),
    StreamDeck(StreamDeckAction),
    Reset,
    NextTab,
    PreviousTab,
    LastTab,
    GotoTab(usize),
    MoveTab(i32),
    CopyToClipboard,
    CopyLastCommandOutput,
    OpenLastCommandOutputInEditor,
    OpenSelectionInEditor,
    OpenScrollbackInEditor,
    PasteFromClipboard,
    PasteFromSelection,
    SelectAll,
    ClearScreen,
    StartSearch,
    ShowLinkHints,
    CopyLinkHints,
    EndSearch,
    SearchSelection,
    NavigateSearch { next: bool },
    ReloadConfig,
    OpenConfig,
    OpenLayout,
    IncreaseFontSize(f32),
    DecreaseFontSize(f32),
    ResetFontSize,
    ScrollToTop,
    ScrollToBottom,
    ScrollToSelection,
    ScrollPageUp,
    ScrollPageDown,
    JumpToPrompt(i32),
    Undo,
    Redo,
}

impl Action {
    pub fn parse(value: &str) -> Result<Self, &'static str> {
        let (name, argument) = value
            .split_once(':')
            .map_or((value, None), |(n, a)| (n, Some(a)));
        let required = || argument.ok_or("keybinding action requires an argument");
        let action = match name {
            "text" => Self::Text(parse_escaped_bytes(required()?)?),
            "csi" => Self::Text([b"\x1b[".as_slice(), required()?.as_bytes()].concat()),
            "esc" => Self::Text([b"\x1b".as_slice(), required()?.as_bytes()].concat()),
            "set_window_theme" => Self::SetWindowTheme(match required()? {
                "config" => None,
                "system" => Some(super::WindowTheme::System),
                "light" => Some(super::WindowTheme::Light),
                "dark" => Some(super::WindowTheme::Dark),
                _ => {
                    return Err(
                        "invalid window appearance; expected config, system, light or dark",
                    );
                }
            }),
            "new_split" => Self::NewSplit(Direction::cardinal(required()?)?),
            "goto_split" => Self::GotoSplit(Direction::parse(required()?)?),
            "resize_split" => {
                let (direction, amount) = required()?
                    .split_once(',')
                    .ok_or("resize_split requires direction,amount")?;
                Self::ResizeSplit {
                    direction: Direction::cardinal(direction)?,
                    amount: amount
                        .parse::<u16>()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("resize amount must be positive")?,
                }
            }
            "goto_tab" => Self::GotoTab(
                required()?
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("tab index must be positive")?,
            ),
            "goto_pin" => Self::GotoPin(
                required()?
                    .parse::<usize>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or("pin index must be positive")?,
            ),
            "move_tab" => Self::MoveTab(required()?.parse().map_err(|_| "invalid tab offset")?),
            "jump_to_prompt" => {
                Self::JumpToPrompt(required()?.parse().map_err(|_| "invalid prompt offset")?)
            }
            "navigate_search" => Self::NavigateSearch {
                next: match required()? {
                    "next" => true,
                    "previous" => false,
                    _ => return Err("invalid search direction"),
                },
            },
            "stream_deck" => Self::StreamDeck(match required()? {
                "needs_input" => StreamDeckAction::NeedsInput,
                "working" => StreamDeckAction::Working,
                "done" => StreamDeckAction::Done,
                "idle" => StreamDeckAction::Idle,
                "back" => StreamDeckAction::Back,
                "next_page" => StreamDeckAction::NextPage,
                "brightness" => StreamDeckAction::Brightness,
                "pull_to_first" => StreamDeckAction::PullToFirst,
                _ => return Err("unsupported Stream Deck command"),
            }),
            "increase_font_size" => {
                Self::IncreaseFontSize(parse_positive(argument.unwrap_or("1"))?)
            }
            "decrease_font_size" => {
                Self::DecreaseFontSize(parse_positive(argument.unwrap_or("1"))?)
            }
            "copy_to_clipboard" if argument.is_none() || argument == Some("mixed") => {
                Self::CopyToClipboard
            }
            "open_config" if argument.is_none() || argument == Some("default") => Self::OpenConfig,
            "close_tab" if argument.is_none() || argument == Some("this") => Self::CloseTab,
            _ if argument.is_some() => return Err("unsupported keybinding action or argument"),
            "ignore" => Self::Ignore,
            "unbind" => Self::Unbind,
            "new_window" => Self::NewWindow,
            "new_tab" => Self::NewTab,
            "close_surface" => Self::CloseSurface,
            "close_window" => Self::CloseWindow,
            "close_all_windows" => Self::CloseAllWindows,
            "quit" => Self::Quit,
            "equalize_splits" => Self::EqualizeSplits,
            "new_floating_pane" => Self::NewFloatingPane,
            "toggle_split_zoom" => Self::ToggleSplitZoom,
            "toggle_quadrant_zoom" => Self::ToggleQuadrantZoom,
            "toggle_quad_root" => Self::ToggleQuadRoot,
            "toggle_quick_terminal" => Self::ToggleQuickTerminal,
            "toggle_fullscreen" => Self::ToggleFullscreen,
            "toggle_background_opacity" => Self::ToggleBackgroundOpacity,
            "toggle_command_palette" => Self::ToggleCommandPalette,
            "toggle_outliner" => Self::ToggleOutliner,
            "toggle_pin" => Self::TogglePin,
            "new_temporary_tmuxx_window" => Self::NewTemporaryTmuxxWindow,
            "new_persistent_tmuxx_window" => Self::NewPersistentTmuxxWindow,
            "copy_window_to_tmuxx" => Self::CopyWindowToTmuxx,
            "connect_tmuxx" => Self::ConnectTmuxx,
            "themes" => Self::Themes,
            "reset" => Self::Reset,
            "next_tab" => Self::NextTab,
            "previous_tab" => Self::PreviousTab,
            "last_tab" => Self::LastTab,
            "paste_from_clipboard" => Self::PasteFromClipboard,
            "copy_last_command_output" => Self::CopyLastCommandOutput,
            "open_last_command_output_in_editor" => Self::OpenLastCommandOutputInEditor,
            "open_selection_in_editor" => Self::OpenSelectionInEditor,
            "open_scrollback_in_editor" => Self::OpenScrollbackInEditor,
            "paste_from_selection" => Self::PasteFromSelection,
            "select_all" => Self::SelectAll,
            "clear_screen" => Self::ClearScreen,
            "start_search" => Self::StartSearch,
            "show_link_hints" => Self::ShowLinkHints,
            "copy_link_hints" => Self::CopyLinkHints,
            "end_search" => Self::EndSearch,
            "search_selection" => Self::SearchSelection,
            "reload_config" => Self::ReloadConfig,
            "open_layout" => Self::OpenLayout,
            "reset_font_size" => Self::ResetFontSize,
            "scroll_to_top" => Self::ScrollToTop,
            "scroll_to_bottom" => Self::ScrollToBottom,
            "scroll_to_selection" => Self::ScrollToSelection,
            "scroll_page_up" => Self::ScrollPageUp,
            "scroll_page_down" => Self::ScrollPageDown,
            "undo" => Self::Undo,
            "redo" => Self::Redo,
            _ => return Err("unsupported keybinding action"),
        };
        Ok(action)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BindingFlags {
    pub global: bool,
    pub all: bool,
    pub consumed: bool,
    pub performable: bool,
}

impl Default for BindingFlags {
    fn default() -> Self {
        Self {
            global: false,
            all: false,
            consumed: true,
            performable: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeyBinding {
    pub trigger: Vec<KeyTrigger>,
    pub flags: BindingFlags,
    pub actions: Vec<Action>,
    pub table: Option<String>,
}

impl KeyBinding {
    pub fn parse(input: &str) -> Result<Self, &'static str> {
        let mut split = input
            .find('=')
            .ok_or("keybinding requires trigger=action")?;
        if (split == 0 || input[..split].ends_with('+')) && input[split + 1..].starts_with('=') {
            split += 1;
        }
        let mut trigger = &input[..split];
        let mut table = None;
        if let Some((name, rest)) = trigger.split_once('/')
            && !name.is_empty()
            && !name.contains(['+', '>'])
        {
            table = Some(name.to_owned());
            trigger = rest;
        }
        let mut flags = BindingFlags::default();
        let mut seen = [false; 4];
        while let Some((prefix, rest)) = trigger.split_once(':') {
            let index = match prefix {
                "global" => 0,
                "all" => 1,
                "unconsumed" => 2,
                "performable" => 3,
                _ => break,
            };
            if seen[index] {
                return Err("duplicate keybinding flag");
            }
            seen[index] = true;
            match index {
                0 => {
                    flags.global = true;
                    flags.all = true;
                }
                1 => flags.all = true,
                2 => flags.consumed = false,
                3 => flags.performable = true,
                _ => unreachable!(),
            }
            trigger = rest;
        }
        let trigger = trigger
            .split('>')
            .map(KeyTrigger::parse)
            .collect::<Result<Vec<_>, _>>()?;
        if flags.global && trigger.iter().any(|trigger| trigger.key == "catch_all") {
            return Err(
                "global bindings require an explicit key; catch_all is only supported locally",
            );
        }
        if trigger.len() > 1 && flags.all {
            return Err("global and all bindings cannot use key sequences");
        }
        if flags.all {
            flags.consumed = true;
        }
        Ok(Self {
            trigger,
            flags,
            actions: vec![Action::parse(&input[split + 1..])?],
            table,
        })
    }
}

pub(super) fn apply(
    bindings: &mut Vec<KeyBinding>,
    chain_target: &mut Option<usize>,
    value: &str,
) -> Result<(), &'static str> {
    if value.is_empty() {
        *bindings = defaults();
        *chain_target = None;
    } else if value == "clear" {
        bindings.clear();
        *chain_target = None;
    } else if let Some(action) = value.strip_prefix("chain=") {
        let action = Action::parse(action)?;
        if action == Action::Unbind {
            return Err("unbind cannot be chained");
        }
        bindings
            .get_mut(chain_target.ok_or("chain requires a preceding binding")?)
            .ok_or("chain requires a preceding binding")?
            .actions
            .push(action);
    } else if let Some(table) = value.strip_suffix('/')
        && !table.is_empty()
        && !table.contains(['=', '+', '>'])
    {
        bindings.retain(|b| b.table.as_deref() != Some(table));
        *chain_target = None;
    } else {
        let binding = KeyBinding::parse(value)?;
        // Replacing a prefix removes its old sequence; a new sequence replaces
        // a scalar binding on its prefix. Sibling sequences remain independent.
        bindings.retain(|b| {
            !(b.table == binding.table
                && (b.trigger.starts_with(&binding.trigger)
                    || binding.trigger.starts_with(&b.trigger)))
        });
        if binding.actions != [Action::Unbind] {
            bindings.push(binding);
            *chain_target = Some(bindings.len() - 1);
        } else {
            *chain_target = None;
        }
    }
    Ok(())
}

pub(super) fn defaults() -> Vec<KeyBinding> {
    let bindings = if cfg!(target_os = "windows") {
        WINDOWS_DEFAULTS
    } else {
        MACOS_DEFAULTS
    };
    bindings
        .iter()
        .map(|s| KeyBinding::parse(s).expect("valid built-in binding"))
        .collect()
}

// Keep terminal control chords (especially Ctrl+C, Ctrl+V and Ctrl+W) available
// to the child. The Windows key belongs to the desktop, not terminal actions.
const WINDOWS_DEFAULTS: &[&str] = &[
    "ctrl+shift+n=new_window",
    "ctrl+shift+t=new_tab",
    "ctrl+shift+w=close_surface",
    "ctrl+alt+w=close_tab",
    "alt+f4=close_window",
    "ctrl+alt+shift+w=close_all_windows",
    "ctrl+shift+q=quit",
    "performable:ctrl+shift+c=copy_to_clipboard",
    "performable:ctrl+shift+v=paste_from_clipboard",
    "performable:shift+insert=paste_from_clipboard",
    "ctrl+alt+shift+v=paste_from_selection",
    "ctrl+shift+a=select_all",
    "performable:ctrl+shift+k=clear_screen",
    "ctrl+shift+d=new_split:right",
    "ctrl+alt+d=new_split:down",
    "ctrl+alt+[=goto_split:previous",
    "ctrl+alt+]=goto_split:next",
    "alt+arrow_left=goto_split:left",
    "alt+arrow_right=goto_split:right",
    "alt+arrow_up=goto_split:up",
    "alt+arrow_down=goto_split:down",
    "alt+shift+arrow_left=resize_split:left,10",
    "alt+shift+arrow_right=resize_split:right,10",
    "alt+shift+arrow_up=resize_split:up,10",
    "alt+shift+arrow_down=resize_split:down,10",
    "ctrl+alt+equal=equalize_splits",
    "alt+enter=toggle_fullscreen",
    "f11=toggle_fullscreen",
    "ctrl+shift+enter=toggle_split_zoom",
    "ctrl+tab=next_tab",
    "ctrl+shift+tab=previous_tab",
    "ctrl+alt+1=goto_tab:1",
    "ctrl+alt+2=goto_tab:2",
    "ctrl+alt+3=goto_tab:3",
    "ctrl+alt+4=goto_tab:4",
    "ctrl+alt+5=goto_tab:5",
    "ctrl+alt+6=goto_tab:6",
    "ctrl+alt+7=goto_tab:7",
    "ctrl+alt+8=goto_tab:8",
    "ctrl+alt+9=last_tab",
    "performable:ctrl+shift+f=start_search",
    "ctrl+shift+h=show_link_hints",
    "performable:ctrl+shift+e=search_selection",
    "performable:escape=end_search",
    "performable:f3=navigate_search:next",
    "performable:shift+f3=navigate_search:previous",
    "ctrl+shift+p=toggle_command_palette",
    "ctrl+,=open_config",
    "ctrl+shift+,=reload_config",
    "ctrl+equal=increase_font_size:1",
    "ctrl+plus=increase_font_size:1",
    "ctrl+-=decrease_font_size:1",
    "ctrl+0=reset_font_size",
    "ctrl+shift+home=scroll_to_top",
    "ctrl+shift+end=scroll_to_bottom",
    "shift+page_up=scroll_page_up",
    "shift+page_down=scroll_page_down",
    "performable:ctrl+shift+j=scroll_to_selection",
    "ctrl+shift+arrow_up=jump_to_prompt:-1",
    "ctrl+shift+arrow_down=jump_to_prompt:1",
    "performable:ctrl+shift+z=undo",
    "performable:ctrl+shift+y=redo",
];

const MACOS_DEFAULTS: &[&str] = &[
    "super+n=new_window",
    "super+t=new_tab",
    "super+w=close_surface",
    "super+alt+w=close_tab",
    "super+shift+w=close_window",
    "super+alt+shift+w=close_all_windows",
    "super+q=quit",
    "performable:super+c=copy_to_clipboard",
    "performable:super+v=paste_from_clipboard",
    "super+shift+v=paste_from_selection",
    "super+a=select_all",
    "performable:super+k=clear_screen",
    "super+d=new_split:right",
    "super+shift+d=new_split:down",
    "super+[=goto_split:previous",
    "super+]=goto_split:next",
    "super+alt+arrow_left=goto_split:left",
    "super+alt+arrow_right=goto_split:right",
    "super+alt+arrow_up=goto_split:up",
    "super+alt+arrow_down=goto_split:down",
    "super+ctrl+arrow_left=resize_split:left,10",
    "super+ctrl+arrow_right=resize_split:right,10",
    "super+ctrl+arrow_up=resize_split:up,10",
    "super+ctrl+arrow_down=resize_split:down,10",
    "super+ctrl+equal=equalize_splits",
    "super+enter=toggle_fullscreen",
    "super+ctrl+f=toggle_fullscreen",
    "super+shift+enter=toggle_split_zoom",
    "ctrl+tab=next_tab",
    "ctrl+shift+tab=previous_tab",
    "super+shift+[=previous_tab",
    "super+shift+]=next_tab",
    "super+1=goto_tab:1",
    "super+2=goto_tab:2",
    "super+3=goto_tab:3",
    "super+4=goto_tab:4",
    "super+5=goto_tab:5",
    "super+6=goto_tab:6",
    "super+7=goto_tab:7",
    "super+8=goto_tab:8",
    "super+9=last_tab",
    "super+shift+1=goto_pin:1",
    "super+shift+2=goto_pin:2",
    "super+shift+3=goto_pin:3",
    "super+shift+4=goto_pin:4",
    "super+shift+5=goto_pin:5",
    "super+shift+6=goto_pin:6",
    "super+shift+7=goto_pin:7",
    "super+shift+8=goto_pin:8",
    "super+shift+9=goto_pin:9",
    "performable:super+f=start_search",
    "super+shift+h=show_link_hints",
    "performable:super+e=search_selection",
    "performable:super+shift+f=end_search",
    "performable:escape=end_search",
    "performable:super+g=navigate_search:next",
    "performable:super+shift+g=navigate_search:previous",
    "super+shift+p=toggle_command_palette",
    "super+,=open_config",
    "super+shift+,=reload_config",
    "super+equal=increase_font_size:1",
    "super+plus=increase_font_size:1",
    "super+-=decrease_font_size:1",
    "super+0=reset_font_size",
    "super+home=scroll_to_top",
    "super+end=scroll_to_bottom",
    "super+page_up=scroll_page_up",
    "super+page_down=scroll_page_down",
    "performable:super+j=scroll_to_selection",
    "super+arrow_up=jump_to_prompt:-1",
    "super+arrow_down=jump_to_prompt:1",
    "super+shift+arrow_up=jump_to_prompt:-1",
    "super+shift+arrow_down=jump_to_prompt:1",
    "performable:super+z=undo",
    "performable:super+shift+z=redo",
    "performable:super+shift+t=undo",
    "super+arrow_left=text:\\x01",
    "super+arrow_right=text:\\x05",
    "super+backspace=text:\\x15",
    "alt+arrow_left=esc:b",
    "alt+arrow_right=esc:f",
];

/// `text:` uses Zig string escapes. Hex escapes represent bytes, not codepoints.
pub fn parse_escaped_bytes(input: &str) -> Result<Vec<u8>, &'static str> {
    let mut output = Vec::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            output.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        match chars.next().ok_or("unfinished string escape")? {
            'n' => output.push(b'\n'),
            'r' => output.push(b'\r'),
            't' => output.push(b'\t'),
            '\\' => output.push(b'\\'),
            '"' => output.push(b'"'),
            '\'' => output.push(b'\''),
            'x' => {
                let a = chars
                    .next()
                    .and_then(|c| c.to_digit(16))
                    .ok_or("invalid hex escape")?;
                let b = chars
                    .next()
                    .and_then(|c| c.to_digit(16))
                    .ok_or("invalid hex escape")?;
                output.push((a * 16 + b) as u8);
            }
            'u' => {
                if chars.next() != Some('{') {
                    return Err("Unicode escape requires braces");
                }
                let mut n = 0u32;
                let mut digits = 0;
                loop {
                    let c = chars.next().ok_or("unfinished Unicode escape")?;
                    if c == '}' {
                        break;
                    }
                    let digit = c.to_digit(16).ok_or("invalid Unicode escape")?;
                    n = n
                        .checked_mul(16)
                        .and_then(|n| n.checked_add(digit))
                        .ok_or("Unicode escape overflow")?;
                    digits += 1;
                }
                if digits == 0 {
                    return Err("empty Unicode escape");
                }
                let c = char::from_u32(n).ok_or("invalid Unicode codepoint")?;
                output.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            _ => return Err("invalid string escape"),
        }
    }
    Ok(output)
}

#[cfg(test)]
mod platform_defaults_tests {
    use super::*;

    #[test]
    fn windows_shortcuts_preserve_shell_control_keys_and_have_no_collisions() {
        let mut triggers = std::collections::HashSet::new();
        for text in WINDOWS_DEFAULTS {
            let binding = KeyBinding::parse(text).unwrap();
            let trigger = &binding.trigger[0];
            assert!(
                !trigger.modifiers.super_key,
                "{text} reserves the Windows key"
            );
            assert!(
                triggers.insert(trigger.clone()),
                "duplicate shortcut: {text}"
            );
            assert!(
                !trigger.modifiers.control
                    || trigger.modifiers.shift
                    || trigger.modifiers.alt
                    || !matches!(trigger.key.as_str(), "c" | "v" | "w" | "z"),
                "{text} intercepts a shell control key"
            );
        }
    }

    #[test]
    fn explicit_super_bindings_keep_their_meaning() {
        let binding = KeyBinding::parse("super+c=copy_to_clipboard").unwrap();
        assert!(binding.trigger[0].modifiers.super_key);
        assert!(!binding.trigger[0].modifiers.control);
    }

    #[test]
    fn copy_window_to_tmuxx_is_bindable_without_arguments() {
        let binding = KeyBinding::parse("super+shift+m=copy_window_to_tmuxx").unwrap();
        assert_eq!(binding.actions, vec![Action::CopyWindowToTmuxx]);
        assert!(Action::parse("copy_window_to_tmuxx:session").is_err());
    }
    #[test]
    fn quad_root_action_is_bindable_without_arguments() {
        let binding = KeyBinding::parse("ctrl+shift+g=toggle_quad_root").unwrap();
        assert_eq!(binding.actions, vec![Action::ToggleQuadRoot]);
        assert!(Action::parse("toggle_quad_root:child").is_err());
    }

    #[test]
    fn link_hint_actions_are_bindable_without_arguments() {
        for (name, action) in [
            ("show_link_hints", Action::ShowLinkHints),
            ("copy_link_hints", Action::CopyLinkHints),
        ] {
            let binding = KeyBinding::parse(&format!("super+shift+h={name}")).unwrap();
            assert_eq!(binding.actions, [action]);
            assert!(Action::parse(&format!("{name}:argument")).is_err());
        }
    }

    #[test]
    fn output_actions_are_bindable_without_arguments() {
        for (name, action) in [
            ("copy_last_command_output", Action::CopyLastCommandOutput),
            (
                "open_last_command_output_in_editor",
                Action::OpenLastCommandOutputInEditor,
            ),
            ("open_selection_in_editor", Action::OpenSelectionInEditor),
            ("open_scrollback_in_editor", Action::OpenScrollbackInEditor),
        ] {
            let binding = KeyBinding::parse(&format!("super+shift+o={name}")).unwrap();
            assert_eq!(binding.actions, [action]);
            assert!(Action::parse(&format!("{name}:argument")).is_err());
        }
    }
}
