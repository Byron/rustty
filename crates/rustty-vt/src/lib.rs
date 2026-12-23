//! Headless terminal state and protocol handling.

/// Optional storage instrumentation for the standalone allocation probe.
#[cfg(feature = "allocation-probe")]
pub mod allocation_probe;

pub mod agent;
pub mod clipboard;
pub mod color;
mod compression;
pub mod dnd;
pub mod extra_cursors;
pub mod formatter;
pub mod glyph;
pub mod graphics;
pub mod input;
pub mod modes;
pub mod notification;
mod packed;
mod page;
mod page_capacity_serde;
mod page_layout;
mod page_list;
mod page_resources;
pub mod pane_metadata;
pub mod paste;
mod printing;
pub mod program_status;
pub mod query;
pub mod render;
pub mod screen;
pub mod search;
pub mod selection;
pub mod selection_gesture;
pub mod snapshot;
mod terminal;
mod terminfo;
pub mod tmux_shell;
pub mod tmux_state;
pub mod unicode;
pub mod visual;

pub use color::TmuxPaneStyle;
pub use color::parse as parse_color;
pub use input::{
    Key, KeyAction, KeyEncodeOptions, KeyEvent, Modifiers, MouseAction, MouseButton,
    MouseEncodeOptions, MouseEvent,
};
pub use page_layout::PageCapacity;
pub use page_list::PageAllocationInfo;
pub use rustty_parser::{Boundaries, BoundaryStop, StringEnd, StringIntroducer, StringKind};
pub use screen::{
    Cell, CellSpan, Color, Cursor, CursorShape, GridPoint, HyperlinkData, HyperlinkId, Row,
    RowView, Screen, ScrollbackLimits, Selection, SemanticContent, Style, TrackedPoint, Underline,
    ViewMetadata,
};
pub use terminal::{Effect, EffectHandler, Margins, Terminal, default_palette};
