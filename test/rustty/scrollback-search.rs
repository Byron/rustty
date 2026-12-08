//! Measure search as a needle is typed into a prepared terminal.
use rustty_vt::{
    ScrollbackLimits, Terminal,
    search::{Status, TerminalSearch},
};
use serde::{Deserialize, Serialize};
use std::{hint::black_box, io::Read, path::PathBuf, time::Instant};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Noop,
    Typing,
    Report,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    data: Option<PathBuf>,
    terminal_rows: u16,
    terminal_cols: u16,
    max_scrollback: usize,
    compress: bool,
    needle: String,
    mode: Mode,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            data: None,
            terminal_rows: 80,
            terminal_cols: 120,
            max_scrollback: 50_000_000,
            compress: false,
            needle: "error".into(),
            mode: Mode::Typing,
        }
    }
}

fn prepare(config: &Config, mut input: impl Read) -> std::io::Result<Terminal> {
    let mut terminal = Terminal::with_limits(
        config.terminal_cols,
        config.terminal_rows,
        ScrollbackLimits {
            bytes: Some(config.max_scrollback),
            lines: None,
        },
    );
    let mut buffer = [0; 64 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        terminal.feed(&buffer[..read]);
    }
    terminal.set_mode(true, 47, false);
    if config.compress {
        terminal.set_scrollback_compression(true);
        terminal.request_scrollback_compression();
        while terminal.compress_scrollback_step() {}
    }
    Ok(terminal)
}

#[derive(Default, Serialize)]
struct Sample {
    prefix_bytes: usize,
    matches: usize,
    elapsed_ns: u128,
    feed_ns: u128,
    max_feed_ns: u128,
    feeds: usize,
}

fn report(terminal: &mut Terminal, needle: &[u8]) -> Sample {
    let start = Instant::now();
    let mut search = TerminalSearch::new(needle);
    let mut sample = Sample {
        prefix_bytes: needle.len(),
        ..Sample::default()
    };
    loop {
        match search.status() {
            Status::Running => {
                search.tick();
            }
            Status::FeedRequired => {
                let start = Instant::now();
                search.feed(terminal, true);
                let ns = start.elapsed().as_nanos();
                sample.feed_ns += ns;
                sample.max_feed_ns = sample.max_feed_ns.max(ns);
                sample.feeds += 1;
            }
            Status::Complete => break,
        }
    }
    sample.matches = search.total_matches();
    sample.elapsed_ns = start.elapsed().as_nanos();
    sample
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("usage: scrollback-search CONFIG.json")?;
    let config: Config = serde_json::from_slice(&std::fs::read(path)?)?;
    let mut terminal = match config.data.as_deref() {
        None => prepare(&config, std::io::empty())?,
        Some(path) if path.as_os_str() == "-" => prepare(&config, std::io::stdin().lock())?,
        Some(path) => prepare(&config, std::fs::File::open(path)?)?,
    };
    let search = |terminal: &mut Terminal, needle: &[u8]| {
        let mut search = TerminalSearch::new(needle);
        search.run(terminal);
        search.total_matches()
    };
    let needle = config.needle.as_bytes();
    let mut matches = Vec::with_capacity(needle.len());
    let mut samples = Vec::new();
    if matches!(config.mode, Mode::Report) {
        samples.reserve(needle.len());
    }
    let start = Instant::now();
    match config.mode {
        Mode::Noop => {
            black_box(&terminal);
        }
        Mode::Typing => {
            for end in 1..=needle.len() {
                matches.push(black_box(search(&mut terminal, &needle[..end])));
            }
        }
        Mode::Report => {
            for end in 1..=needle.len() {
                let sample = report(&mut terminal, &needle[..end]);
                matches.push(sample.matches);
                samples.push(sample);
            }
        }
    }
    let elapsed_ns = start.elapsed().as_nanos();
    println!(
        "{}",
        serde_json::json!({"elapsed_ns": elapsed_ns, "matches": matches, "samples": samples})
    );
    Ok(())
}

#[test]
fn reports_matches_in_visible_and_compressed_history() {
    let bytes = b"an error here\r\n".repeat(1000);
    for compress in [false, true] {
        let config = Config {
            terminal_rows: 4,
            terminal_cols: 40,
            max_scrollback: 1_000_000,
            compress,
            ..Config::default()
        };
        let mut terminal = prepare(&config, bytes.as_slice()).unwrap();
        assert!(terminal.screen().history_len() > 0);
        let sample = report(&mut terminal, b"error");
        assert_eq!(sample.matches, 1000);
        assert!(sample.feeds > 1);
    }
}
