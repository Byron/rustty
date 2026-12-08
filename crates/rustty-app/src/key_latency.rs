//! Sample the normal terminal draw path against Metal's on-screen presentation clock.
use super::{App, Host, Id, Result, native_cursor, vt};
use block2::RcBlock;
use objc2::{
    msg_send,
    runtime::{AnyClass, AnyObject, ClassBuilder, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType, NSView, NSWindowOcclusionState};
use objc2_core_graphics::CGDisplayIsBuiltin;
use objc2_foundation::{NSPoint, NSString};
use objc2_metal::MTLDrawable;
use objc2_quartz_core::{CACurrentMediaTime, CAMetalLayer};
use serde::Serialize;
use std::{
    cell::RefCell,
    fs,
    path::Path,
    ptr::NonNull,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use winit::{
    event::ElementState, event_loop::ActiveEventLoop, monitor::MonitorHandle,
    platform::macos::MonitorHandleExtMacOS,
};

const READY: &str = "Rustty key latency";
const WARMUP: usize = 10;
const SAMPLES: usize = 100;
pub(super) const COMMAND: &str =
    "stty raw -echo && printf '\\033[2J\\033[HRustty key latency\\r\\n' && exec /bin/cat";

type Frames = Arc<Mutex<Vec<Frame>>>;

#[derive(Serialize)]
struct Frame {
    echoed_keys: usize,
    draw_started_s: f64,
    acquired_s: Option<f64>,
    submitted_s: Option<f64>,
    presented_s: Option<f64>,
}

#[derive(Serialize)]
struct Key {
    sent_s: f64,
    received_s: Option<f64>,
    output_seen_s: Option<f64>,
}

struct Target {
    window: Id,
    pane: Id,
    columns: usize,
}

pub(super) struct Benchmark {
    interval: Duration,
    builtin: bool,
    origin: f64,
    target: Option<Target>,
    keys: Vec<Key>,
    frames: Frames,
    output_seen: usize,
}

impl Benchmark {
    pub(super) fn from_env() -> Result<Option<Self>> {
        let interval = match std::env::var("RUSTTY_SMOKE_KEY_LATENCY").as_deref() {
            Ok("30") => 30,
            Ok("100") => 100,
            Err(std::env::VarError::NotPresent) => return Ok(None),
            _ => return Err("RUSTTY_SMOKE_KEY_LATENCY must be 30 or 100 milliseconds".into()),
        };
        let builtin = match std::env::var("RUSTTY_SMOKE_KEY_LATENCY_DISPLAY").as_deref() {
            Ok("builtin") => true,
            Ok("primary") | Err(std::env::VarError::NotPresent) => false,
            _ => return Err("RUSTTY_SMOKE_KEY_LATENCY_DISPLAY must be builtin or primary".into()),
        };
        Ok(Some(Self {
            interval: Duration::from_millis(interval),
            builtin,
            origin: CACurrentMediaTime(),
            target: None,
            keys: Vec::with_capacity(WARMUP + SAMPLES),
            frames: Arc::new(Mutex::new(Vec::with_capacity(3 * (WARMUP + SAMPLES)))),
            output_seen: 0,
        }))
    }

    pub(super) fn monitor(&self, event_loop: &ActiveEventLoop) -> Result<MonitorHandle> {
        if self.builtin {
            event_loop
                .available_monitors()
                .find(is_builtin)
                .ok_or_else(|| "no built-in display for key latency sampling".into())
        } else {
            event_loop
                .primary_monitor()
                .ok_or_else(|| "no primary display for key latency sampling".into())
        }
    }

    pub(super) fn step(
        &mut self,
        app: &mut App,
        directory: &Path,
        next: &mut Instant,
    ) -> Result<bool> {
        let now = Instant::now();
        if now < *next {
            return Ok(false);
        }
        *next = now + self.interval;
        let Some(window_id) = app.windows.keys().copied().next() else {
            return Ok(false);
        };
        let host = &app.windows[&window_id];
        let Some(pane) = app.focused(host.id) else {
            return Ok(false);
        };
        if host.frames == 0 || !host.visible {
            return Ok(false);
        }
        if host.window.has_focus() {
            return Err("key latency benchmark window must stay inactive".into());
        }
        let view = native_cursor::view(&host.window)?;
        let window = view.window().ok_or("key latency window was closed")?;
        if !window
            .occlusionState()
            .contains(NSWindowOcclusionState::Visible)
        {
            if self.keys.is_empty() {
                return Ok(false);
            }
            return Err("key latency window was occluded during sampling".into());
        }
        let Some(visible_pane) = app.panes.get(&pane) else {
            return Ok(false);
        };
        let terminal = visible_pane.session.terminal()?;
        if self.target.is_none() {
            let screen = terminal.screen();
            if screen.row_text(screen.row(0)) != READY || screen.cursor.row != 1 {
                return Ok(false);
            }
            let columns = screen.columns;
            if columns * (screen.height() - 1) < WARMUP + SAMPLES {
                return Err("key latency benchmark grid is too small for all echoes".into());
            }
            let layer = host.cursor.layer.as_ref().map_or_else(
                || native_cursor::main_layer(&host.window, None),
                native_cursor::NativeCursorLayer::main_layer,
            )?;
            install_hook(&layer)?;
            self.target = Some(Target {
                window: host.id,
                pane,
                columns,
            });
            drop(terminal);
            let host = app.windows.get_mut(&window_id).unwrap();
            // Match the focused terminal drawing path without taking native focus.
            host.focused = true;
            host.focus_hint.focus(Some(pane), now);
            host.focus_hint.dismiss();
            host.repaint();
            *next = now + Duration::from_secs(2);
            return Ok(false);
        }
        let target = self.target.as_ref().unwrap();
        if target.window != host.id
            || target.pane != pane
            || target.columns != terminal.screen().columns
        {
            return Err("the key latency benchmark pane moved or changed size".into());
        }
        if self.keys.len() == WARMUP + SAMPLES {
            if echoed(terminal.screen()) != Some(self.keys.len())
                || !complete_echo(&terminal, self.keys.len())
            {
                return Ok(false);
            }
            drop(terminal);
            return self.finish(host, directory);
        }
        drop(terminal);
        self.keys.push(Key {
            sent_s: self.elapsed(),
            received_s: None,
            output_seen_s: None,
        });
        send_key(view, window.windowNumber())?;
        Ok(false)
    }

    fn elapsed(&self) -> f64 {
        CACurrentMediaTime() - self.origin
    }

    pub(super) fn timeout(&self) -> Box<dyn std::error::Error> {
        let frames = self.frames.lock().unwrap();
        format!(
            "key latency benchmark timed out on the test display ({} sent, {} received, {} echoed, {} drawables, {} presented)",
            self.keys.len(),
            self.keys.iter().filter(|key| key.received_s.is_some()).count(),
            self.output_seen,
            frames.iter().filter(|frame| frame.acquired_s.is_some()).count(),
            frames.iter().filter(|frame| frame.presented_s.is_some_and(|time| time > 0.0)).count(),
        ).into()
    }

    pub(super) fn pane(&self, window: Id) -> Option<Id> {
        self.target
            .as_ref()
            .filter(|target| target.window == window)
            .map(|target| target.pane)
    }

    pub(super) fn key_received(&mut self, window: Id, key: &winit::event::KeyEvent) {
        if self.pane(window).is_some()
            && key.state == ElementState::Pressed
            && key.text.as_deref() == Some("a")
        {
            let now = self.elapsed();
            if let Some(key) = self.keys.iter_mut().find(|key| key.received_s.is_none()) {
                key.received_s = Some(now);
            }
        }
    }

    pub(super) fn output(&mut self, pane: Id, terminal: &vt::Terminal) {
        if self
            .target
            .as_ref()
            .is_some_and(|target| target.pane == pane)
            && let Some(count) = echoed(terminal.screen())
            && count > self.output_seen
        {
            let now = self.elapsed();
            let count = count.min(self.keys.len());
            for key in &mut self.keys[self.output_seen..count] {
                key.output_seen_s = Some(now);
            }
            self.output_seen = count;
        }
    }

    pub(super) fn begin_frame(&self, echoed_keys: usize, draw_started_s: f64) -> FrameTrace {
        let mut frames = self.frames.lock().unwrap();
        let index = frames.len();
        frames.push(Frame {
            echoed_keys,
            draw_started_s: draw_started_s - self.origin,
            acquired_s: None,
            submitted_s: None,
            presented_s: None,
        });
        let trace = FrameTrace {
            index,
            origin: self.origin,
            frames: self.frames.clone(),
        };
        FRAME.with_borrow_mut(|active| *active = Some(trace.clone()));
        trace
    }

    fn finish(&self, host: &Host, directory: &Path) -> Result<bool> {
        let display_sync = host
            .cursor
            .layer
            .as_ref()
            .map_or_else(
                || native_cursor::main_layer(&host.window, None),
                native_cursor::NativeCursorLayer::main_layer,
            )?
            .displaySyncEnabled();
        let frames = self.frames.lock().unwrap();
        let Some(samples) = samples(&self.keys, &frames, WARMUP) else {
            return Ok(false);
        };
        let first = self.keys[WARMUP].received_s.unwrap();
        let last = samples.last().unwrap().presented_s;
        let measured = frames
            .iter()
            .filter(|frame| (first..=last).contains(&frame.draw_started_s));
        let monitor = host.window.current_monitor();
        let monitor_builtin = monitor.as_ref().map(is_builtin);
        if self.builtin && monitor_builtin != Some(true) {
            return Err("key latency window was outside the built-in display".into());
        }
        let size = host.window.inner_size();
        let received_to_present = samples.iter().map(|sample| sample.key_to_present_ms);
        let report = serde_json::json!({
            "key_count": SAMPLES,
            "warmup_keys": WARMUP,
            "interval_ms": self.interval.as_millis(),
            "monitor": monitor.as_ref().and_then(|monitor| monitor.name()),
            "monitor_builtin": monitor_builtin,
            "refresh_millihertz": monitor.and_then(|monitor| monitor.refresh_rate_millihertz()),
            "display_sync": display_sync,
            "size_pixels": [size.width, size.height],
            "columns": self.target.as_ref().unwrap().columns,
            "scale_factor": host.window.scale_factor(),
            "draws": measured.clone().filter(|frame| frame.acquired_s.is_some()).count(),
            "presented_draws": measured.filter(|frame| frame.presented_s.is_some_and(|time| time > 0.0)).count(),
            "keys_with_stale_draws": samples.iter().filter(|sample| sample.stale_draws > 0).count(),
            "keys_with_stale_presentations": samples.iter().filter(|sample| sample.stale_presentations > 0).count(),
            "key_to_present_ms": percentiles(received_to_present),
            "key_to_output_ms": percentiles(samples.iter().filter_map(|sample| sample.key_to_output_ms)),
            "output_to_present_ms": percentiles(samples.iter().filter_map(|sample| sample.output_to_present_ms)),
            "keys": self.keys,
            "frames": &*frames,
            "samples": samples,
        });
        fs::write(
            directory.join("key-latency.json"),
            serde_json::to_vec_pretty(&report)?,
        )?;
        Ok(true)
    }
}

fn is_builtin(monitor: &MonitorHandle) -> bool {
    CGDisplayIsBuiltin(monitor.native_id())
}

/// The echo occupies the blank rows after the readiness line.
pub(super) fn echoed(screen: &vt::Screen) -> Option<usize> {
    (screen.viewport_offset == 0 && screen.cursor.row > 0).then(|| {
        (screen.cursor.row - 1) * screen.columns
            + screen.cursor.col
            + usize::from(screen.cursor.pending_wrap)
    })
}

fn complete_echo(terminal: &vt::Terminal, length: usize) -> bool {
    terminal
        .screen()
        .rows()
        .skip(1)
        .flat_map(|row| row.cells())
        .take(length)
        .filter(|cell| cell.codepoint() == Some('a'))
        .count()
        == length
}

fn send_key(view: &NSView, window_number: isize) -> Result<()> {
    let text = NSString::from_str("a");
    for kind in [NSEventType::KeyDown, NSEventType::KeyUp] {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind, NSPoint::ZERO, NSEventModifierFlags::empty(), CACurrentMediaTime(),
            window_number, None, &text, &text, false, 0, // ANSI A
        ).ok_or("could not construct the benchmark key event")?;
        if kind == NSEventType::KeyDown {
            view.keyDown(&event);
        } else {
            view.keyUp(&event);
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct Sample {
    key_to_present_ms: f64,
    key_to_output_ms: Option<f64>,
    output_to_present_ms: Option<f64>,
    presented_s: f64,
    stale_draws: usize,
    stale_presentations: usize,
}

fn samples(keys: &[Key], frames: &[Frame], warmup: usize) -> Option<Vec<Sample>> {
    keys.iter()
        .enumerate()
        .skip(warmup)
        .map(|(index, key)| {
            let received = key.received_s?;
            let presented = frames
                .iter()
                .filter(|frame| frame.echoed_keys > index)
                .filter_map(|frame| frame.presented_s.filter(|&time| time >= received))
                .min_by(f64::total_cmp)?;
            let stale = frames.iter().filter(|frame| {
                frame.echoed_keys <= index && (received..presented).contains(&frame.draw_started_s)
            });
            Some(Sample {
                key_to_present_ms: (presented - received) * 1000.0,
                key_to_output_ms: key.output_seen_s.map(|time| (time - received) * 1000.0),
                output_to_present_ms: key
                    .output_seen_s
                    .filter(|&time| time <= presented)
                    .map(|time| (presented - time) * 1000.0),
                presented_s: presented,
                stale_draws: stale
                    .clone()
                    .filter(|frame| frame.acquired_s.is_some())
                    .count(),
                stale_presentations: stale
                    .filter(|frame| {
                        frame
                            .presented_s
                            .is_some_and(|time| (received..presented).contains(&time))
                    })
                    .count(),
            })
        })
        .collect()
}

fn percentiles(values: impl Iterator<Item = f64>) -> serde_json::Value {
    let mut values: Vec<_> = values.collect();
    values.sort_unstable_by(f64::total_cmp);
    let len = values.len();
    if len == 0 {
        return serde_json::Value::Null;
    }
    serde_json::json!({
        "median": (values[(len - 1) / 2] + values[len / 2]) * 0.5,
        "p95": values[(len * 95).div_ceil(100) - 1],
        "max": values[len - 1],
    })
}

thread_local! {
    static FRAME: RefCell<Option<FrameTrace>> = const { RefCell::new(None) };
}

#[derive(Clone)]
pub(super) struct FrameTrace {
    index: usize,
    origin: f64,
    frames: Frames,
}

impl FrameTrace {
    pub(super) fn submitted(&self) {
        let mut frames = self.frames.lock().unwrap();
        if frames[self.index].acquired_s.is_some() {
            frames[self.index].submitted_s = Some(CACurrentMediaTime() - self.origin);
        }
        FRAME.with_borrow_mut(|active| {
            active.take();
        });
    }
}

fn install_hook(layer: &CAMetalLayer) -> Result<()> {
    static CLASS: OnceLock<&AnyClass> = OnceLock::new();
    let current = layer.class();
    let class = CLASS.get_or_init(|| {
        let mut builder = ClassBuilder::new(c"RusttyLatencyMetalLayer", current).unwrap();
        // SAFETY: nextDrawable takes no arguments and returns an autoreleased Objective-C object.
        unsafe {
            builder.add_method(
                sel!(nextDrawable),
                next_drawable as unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
            )
        };
        builder.register()
    });
    if class.superclass() != Some(current) || class.instance_size() != current.instance_size() {
        return Err("unexpected Metal layer class for presentation tracing".into());
    }
    // SAFETY: main-thread installation on the benchmark's layer, with no added ivars.
    unsafe { AnyObject::set_class(layer, class) };
    Ok(())
}

unsafe extern "C-unwind" fn next_drawable(layer: *mut AnyObject, _: Sel) -> *mut AnyObject {
    // SAFETY: Objective-C passes the installed method its live layer receiver.
    let layer = unsafe { &*layer };
    let superclass = layer.class().superclass().unwrap();
    // SAFETY: preserve nextDrawable's autoreleased return convention for WGPU.
    let raw: *mut AnyObject = unsafe { msg_send![super(layer, superclass), nextDrawable] };
    if let Some(raw) = NonNull::new(raw.cast::<ProtocolObject<dyn MTLDrawable>>())
        && let Some(trace) = FRAME.with_borrow(|active| active.clone())
    {
        trace.frames.lock().unwrap()[trace.index].acquired_s =
            Some(CACurrentMediaTime() - trace.origin);
        let block = RcBlock::new(move |drawable: NonNull<ProtocolObject<dyn MTLDrawable>>| {
            // SAFETY: Metal supplies the live drawable for the duration of the callback.
            let presented = unsafe { drawable.as_ref() }.presentedTime();
            trace.frames.lock().unwrap()[trace.index].presented_s = Some(if presented > 0.0 {
                presented - trace.origin
            } else {
                0.0
            });
        });
        // SAFETY: nextDrawable returns an MTLDrawable and Metal copies the valid block.
        unsafe { raw.as_ref().addPresentedHandler(RcBlock::as_ptr(&block)) };
    }
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn echo_count_includes_the_last_column_and_wraps() {
        let mut terminal = vt::Terminal::new(4, 3, 0);
        terminal.feed(b"tag\r\naaaa");
        assert_eq!(echoed(terminal.screen()), Some(4));
        terminal.feed(b"a");
        assert_eq!(echoed(&terminal.screen().snapshot_viewport()), Some(5));
        assert!(complete_echo(&terminal, 5));
        assert!(!complete_echo(&terminal, 6));
    }

    #[test]
    fn latency_uses_first_presented_echo_and_counts_stale_frames() {
        let keys = [Key {
            sent_s: 0.9,
            received_s: Some(1.0),
            output_seen_s: Some(1.125),
        }];
        let frame = |echoed_keys, draw_started_s, presented_s| Frame {
            echoed_keys,
            draw_started_s,
            acquired_s: Some(draw_started_s),
            submitted_s: Some(draw_started_s),
            presented_s: Some(presented_s),
        };
        let frames = [
            frame(0, 1.01, 1.0625),
            frame(1, 1.14, 0.0),
            frame(1, 1.16, 1.25),
            frame(1, 1.51, 1.75),
        ];
        let samples = samples(&keys, &frames, 0).unwrap();
        assert_eq!(samples[0].key_to_present_ms, 250.0);
        assert_eq!(samples[0].output_to_present_ms, Some(125.0));
        assert_eq!(samples[0].stale_draws, 1);
        assert_eq!(samples[0].stale_presentations, 1);
    }
}
