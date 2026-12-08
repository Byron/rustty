//! Rebuild a prepared viewport's AccessKit text and compare it with a cached tree.
use egui::accesskit::{Node, Role, TreeId, TreeUpdate};
use rustty::vt::{Screen, Terminal};
use rustty_app::accessibility::TerminalText;
use serde::Deserialize;
use std::{hint::black_box, io::Read, path::PathBuf, time::Instant};

const STYLED_LINE: &[u8] = "\x1b[38;2;200;100;50mstyled\x1b[0m plain 日本語 wide   gap".as_bytes();

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Noop,
    Text,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    data: Option<PathBuf>,
    terminal_cols: u16,
    terminal_rows: u16,
    loops: u32,
    mode: Mode,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data: None,
            terminal_cols: 120,
            terminal_rows: 80,
            loops: 1,
            mode: Mode::Text,
        }
    }
}

fn snapshot(screen: &Screen) -> TreeUpdate {
    let text = TerminalText::new(1, screen, [0.0; 2], [8.0, 16.0]);
    let id = text.id.accesskit_id();
    let mut update = TreeUpdate {
        nodes: vec![(id, Node::new(Role::Terminal))],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: id,
    };
    text.append_to(&mut update);
    update
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("usage: accessibility-text CONFIG.json")?;
    let config: Config = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut terminal = Terminal::new(config.terminal_cols, config.terminal_rows, 0);
    if let Some(path) = config.data {
        let mut bytes = Vec::new();
        if path.as_os_str() == "-" {
            std::io::stdin().read_to_end(&mut bytes)?;
        } else {
            bytes = std::fs::read(path)?;
        }
        for chunk in bytes.chunks(4096) {
            terminal.feed(chunk);
        }
    } else {
        for row in 0..terminal.rows {
            if row > 0 {
                terminal.feed(b"\r\n");
            }
            terminal.feed(STYLED_LINE);
        }
    }

    let screen = terminal.screen().snapshot_viewport();
    let cached = snapshot(&screen);
    let iterations = 100 * u64::from(config.loops);
    let start = Instant::now();
    let mut changes = 0;
    for _ in 0..iterations {
        match config.mode {
            Mode::Noop => {
                for row in screen.rows() {
                    black_box(row.cells.len());
                }
            }
            Mode::Text => {
                changes += usize::from(black_box(snapshot(&screen)) != cached);
            }
        }
    }
    let elapsed_ns = start.elapsed().as_nanos();
    assert_eq!(changes, 0);
    println!(
        "{}",
        serde_json::json!({"elapsed_ns":elapsed_ns,"iterations":iterations,"text_runs":cached.nodes.len()-1})
    );
    Ok(())
}

#[test]
fn snapshot_contains_styled_text_and_double_width_cells() {
    let mut terminal = Terminal::new(40, 2, 0);
    terminal.feed(STYLED_LINE);
    let snapshot = snapshot(terminal.screen());
    let first = &snapshot.nodes[1].1;
    assert_eq!(
        first.value().unwrap().trim_end(),
        "styled plain 日本語 wide   gap"
    );
    assert_eq!(first.character_widths().unwrap()[13..16], [16.0; 3]);
    assert_eq!(snapshot.nodes.len(), 3);
}
