//! PTY ownership and background IO. No windowing or GPU dependency.
use crate::config::{
    Command, Config, CursorStyle, GraphemeWidthMethod, ShellIntegration, TerminalColor,
};
use portable_pty::{Child, CommandBuilder, ExitStatus, PtySize, native_pty_system};
use rustty_vt::{CursorShape, Effect, Screen, ScrollbackLimits, Terminal, query};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

mod drag;
mod notifications;
mod read;
mod shell;
pub(crate) use drag::new_identity as new_drag_identity;
pub use shell::{ShellInfo, ShellKind, default_shell, resolve_shell};

const MAX_PENDING_INPUT: usize = 16 * 1024 * 1024;

/// Preserve terminal input kind across queues and native multiplexer connections.
#[derive(Clone, Debug, serde::Serialize)]
#[serde(tag = "kind", content = "data")]
pub enum Input {
    Key {
        event: rustty_vt::KeyEvent,
        options: rustty_vt::KeyEncodeOptions,
    },
    Text(Vec<u8>),
    Paste(Vec<u8>),
    Mouse(Vec<u8>),
    Reply(Vec<u8>),
}
impl Input {
    fn acknowledges_program_status(&self) -> bool {
        match self {
            Self::Key { event, .. } => rustty_vt::program_status::acknowledges_key(event),
            Self::Text(data) => !data.is_empty(),
            Self::Paste(_) | Self::Mouse(_) | Self::Reply(_) => false,
        }
    }
    pub fn queue_bytes(&self) -> usize {
        match self {
            Self::Key { event, .. } => {
                std::mem::size_of::<Self>() + event.text.as_ref().map_or(0, String::len)
            }
            Self::Text(data) | Self::Paste(data) | Self::Mouse(data) | Self::Reply(data) => {
                data.len()
            }
        }
    }
    pub fn encode(&self, terminal: &Terminal) -> Vec<u8> {
        match self {
            Self::Key { event, options } => terminal.encode_key_with_options(event, *options),
            Self::Paste(data) => terminal.encode_paste(data),
            Self::Text(data) | Self::Mouse(data) | Self::Reply(data) => data.clone(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct SessionOptions {
    pub cols: u16,
    pub rows: u16,
    pub working_directory: Option<PathBuf>,
    pub command: Option<Command>,
    pub resources: Option<PathBuf>,
    /// Initial host state is installed before the child can issue queries.
    pub color_scheme: Option<query::ColorScheme>,
    /// Initial background override. Applications can replace it or reset to the theme.
    pub background: Option<[u8; 3]>,
    pub visible: bool,
    pub focused: bool,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self {
            cols: 80,
            rows: 24,
            working_directory: None,
            command: None,
            resources: None,
            color_scheme: None,
            background: None,
            visible: true,
            focused: false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum SessionEvent {
    Effect(Effect),
    /// Metadata seen in pane output; only the elected host delivers the notification.
    NotificationObserved {
        title: Vec<u8>,
        body: Vec<u8>,
    },
    /// Elected native host action; pane metadata is observed separately in output order.
    NotificationDelivery {
        title: Vec<u8>,
        body: Vec<u8>,
    },
    /// An elected OSC 99 command, never reconstructed from view output.
    DesktopNotificationDelivery(rustty_vt::notification::Command),
    Exited {
        code: u32,
        signal: Option<String>,
        /// Wall time observed by the child owner, independent of event delivery.
        runtime: Duration,
    },
    OutputClosed,
    Error(String),
}

enum IoCommand {
    Write(Vec<u8>),
    Notification(notifications::QueuedReply),
    Linefeed(bool),
    HostReport(Vec<u8>),
    Resize { size: PtySize, reply: Vec<u8> },
    Compress,
    Close,
}

/// A viewport snapshot owns only visible rows, so font shaping never holds a
/// terminal lock or copies the scrollback history.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub screen: Screen,
    pub cols: u16,
    pub rows: u16,
    pub generation: u64,
    pub foreground: [u8; 3],
    pub background: [u8; 3],
    pub palette: Vec<[u8; 3]>,
    pub cursor_color: Option<[u8; 3]>,
    pub title: String,
    pub working_directory: String,
}

pub struct Session {
    wake: Arc<dyn Fn() + Send + Sync>,
    shell: ShellInfo,
    attached: Option<crate::tmuxx::PaneInput>,
    terminal: Arc<Mutex<Terminal>>,
    input: mpsc::Sender<IoCommand>,
    events: mpsc::Receiver<SessionEvent>,
    pending_input: Arc<PendingInput>,
    notification_input: Arc<PendingInput>,
    compression_pending: Arc<AtomicBool>,
    restored: Arc<Mutex<Option<RestoredOutput>>>,
    exited: Arc<AtomicBool>,
    drag: Mutex<drag::Cache>,
    #[cfg(target_os = "macos")]
    close_child: Option<std::os::unix::net::UnixStream>,
    #[cfg(not(target_os = "macos"))]
    close_child: Option<mpsc::Sender<()>>,
}

struct RestoredOutput {
    history: Terminal,
    first_output: Option<Instant>,
    last_output: Option<Instant>,
}

fn finish_restored_output(
    terminal: &mut Terminal,
    restored: &mut Option<RestoredOutput>,
) -> io::Result<bool> {
    let Some(mut output) = restored.take() else {
        return Ok(false);
    };
    rustty_vt::visual::finish_restore(&mut output.history, terminal)?;
    Ok(true)
}

fn error(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

impl Session {
    pub fn spawn(
        config: &Config,
        options: SessionOptions,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        Self::spawn_with_visual(config, options, wake, None)
    }

    /// Start a fresh child beneath imported display history, without replaying output.
    pub fn spawn_restored(
        config: &Config,
        options: SessionOptions,
        wake: Arc<dyn Fn() + Send + Sync>,
        bytes: &[u8],
    ) -> io::Result<Self> {
        let visual = serde_json::from_slice(bytes).map_err(error)?;
        Self::spawn_with_visual(config, options, wake, Some(visual))
    }

    /// Capture local or attached pane display without affecting its child or input.
    pub fn capture_visual_state(&self) -> io::Result<Vec<u8>> {
        let mut terminal = self.terminal()?;
        let mut restored = self.restored.lock().map_err(error)?;
        if restored
            .as_ref()
            .is_some_and(|output| output.first_output.is_some())
        {
            finish_restored_output(&mut terminal, &mut restored)?;
        }
        let visual = rustty_vt::visual::VisualSnapshot::capture(
            restored
                .as_ref()
                .map_or(&*terminal, |output| &output.history),
        )?;
        let encoded = serde_json::to_vec(&visual).map_err(error);
        terminal.request_scrollback_compression();
        if terminal.scrollback_compression() {
            self.schedule_compression();
        }
        encoded
    }

    /// Validate a display before the application changes its current workspace.
    pub fn validate_visual_state(bytes: &[u8]) -> io::Result<()> {
        let visual: rustty_vt::visual::VisualSnapshot =
            serde_json::from_slice(bytes).map_err(error)?;
        visual.validate()
    }

    fn spawn_with_visual(
        config: &Config,
        options: SessionOptions,
        wake: Arc<dyn Fn() + Send + Sync>,
        visual: Option<rustty_vt::visual::VisualSnapshot>,
    ) -> io::Result<Self> {
        let cols = options.cols.max(1);
        let rows = options.rows.max(1);
        let pair = native_pty_system()
            .openpty(PtySize {
                cols,
                rows,
                ..PtySize::default()
            })
            .map_err(error)?;
        let (command, shell) = command(config, &options)?;
        let terminfo_name = command
            .get_env("TERM")
            .map(|name| name.as_encoded_bytes().to_vec());
        // Prepare handles before launching a child: any failure here has no
        // process to kill or reap. Retaining the slave keeps the reader from
        // seeing EOF while the workers are starting.
        let reader = pair.master.try_clone_reader().map_err(error)?;
        let mut writer = pair.master.take_writer().map_err(error)?;

        let mut terminal = Terminal::with_limits(cols, rows, scrollback_limits(config));
        terminal.set_scrollback_memory_limit(config.scrollback_limit_bytes);
        // Like Ghostty, this policy applies to new sessions, not config reloads.
        terminal.set_default_mode(
            true,
            2027,
            config.grapheme_width_method == GraphemeWidthMethod::Unicode,
        );
        terminal.terminfo_name = terminfo_name;
        terminal.shell_command_events = true;
        terminal.agent_status_events = true;
        terminal.program_status_events = true;
        terminal.notification_capabilities = Some(rustty_vt::notification::Capabilities {
            buttons: true,
            close_events: true,
        });
        terminal.program_status_focus(options.visible && options.focused);
        terminal.linefeed_mode_events = true;
        terminal.query_defaults.color_scheme = options.color_scheme;
        terminal.query_defaults.focused = Some(options.focused);
        terminal.query_defaults.size = Some(terminal.query_size());
        terminal.visible = options.visible;
        apply_appearance(&mut terminal, config);
        if let Some(background) = options.background {
            terminal.set_color_override(rustty_vt::color::Target::Background, Some(background));
        }
        terminal.working_directory = options
            .working_directory
            .as_ref()
            .or(config.working_directory.as_ref())
            .map_or_else(
                || {
                    crate::app_paths::home_dir()
                        .map(|path| path.to_string_lossy().into_owned())
                        .unwrap_or_default()
                },
                |path| path.to_string_lossy().into_owned(),
            );
        let restored = Arc::new(Mutex::new(if let Some(visual) = visual {
            let mut history = terminal.clone();
            visual.restore_into(&mut history)?;
            Some(RestoredOutput {
                history,
                first_output: None,
                last_output: None,
            })
        } else {
            None
        }));
        let terminal = Arc::new(Mutex::new(terminal));
        let (input, input_rx) = mpsc::channel();
        let (events_tx, events) = mpsc::sync_channel(256);
        let pending_input = Arc::new(PendingInput::default());
        let notification_input = Arc::new(PendingInput::default());
        let compression_pending = Arc::new(AtomicBool::new(false));
        let exited = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "macos")]
        let (close_child, child_closed) = std::os::unix::net::UnixStream::pair()?;
        #[cfg(not(target_os = "macos"))]
        let (close_child, child_closed) = mpsc::channel();
        let (started_tx, started) = mpsc::sync_channel(1);

        let writer_events = events_tx.clone();
        let writer_wake = wake.clone();
        let writer_pending = pending_input.clone();
        let writer_notifications = notification_input.clone();
        let writer_terminal = terminal.clone();
        let writer_restored = restored.clone();
        let writer_compression = compression_pending.clone();
        thread::Builder::new()
            .name("rustty-pty-write".into())
            .spawn(move || {
                let master = pair.master;
                let mut linefeed = false;
                let mut compression_generation = 0;
                let mut compression_quiet = false;
                loop {
                    let comparing = writer_restored.lock().is_ok_and(|output| output.is_some());
                    let compressing = writer_compression.load(Ordering::Acquire);
                    let command = if comparing || compressing {
                        let delay = if compressing && compression_quiet && !comparing {
                            10
                        } else {
                            100
                        };
                        match input_rx.recv_timeout(Duration::from_millis(delay)) {
                            Ok(command) => command,
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                let result = (|| {
                                    let mut terminal = writer_terminal.lock().map_err(error)?;
                                    let mut restored = writer_restored.lock().map_err(error)?;
                                    // shortcut: shells without prompt markers settle after 100 ms idle;
                                    // use explicit prompt completion if slow startup redraws need it.
                                    let ready = restored.as_ref().is_some_and(|output| {
                                        output.last_output.is_some_and(|time| {
                                            time.elapsed() >= Duration::from_millis(100)
                                        }) || output.first_output.is_some_and(|time| {
                                            time.elapsed() >= Duration::from_secs(1)
                                        })
                                    });
                                    let changed = if ready {
                                        finish_restored_output(&mut terminal, &mut restored)?
                                    } else {
                                        false
                                    };
                                    if compressing {
                                        compression_quiet =
                                            terminal.generation == compression_generation;
                                        compression_generation = terminal.generation;
                                        if compression_quiet && !terminal.compress_scrollback_step()
                                        {
                                            // Clear under the terminal lock so a subsequent
                                            // read cannot lose its coalesced maintenance wake.
                                            writer_compression.store(false, Ordering::Release);
                                            compression_quiet = false;
                                        }
                                    }
                                    Ok::<_, io::Error>(changed)
                                })();
                                match result {
                                    Ok(true) => writer_wake(),
                                    Ok(false) => {}
                                    Err(e) => {
                                        let _ =
                                            writer_events.send(SessionEvent::Error(e.to_string()));
                                        writer_wake();
                                    }
                                }
                                continue;
                            }
                        }
                    } else {
                        let Ok(command) = input_rx.recv() else { break };
                        command
                    };
                    let mut notify = true;
                    let result = match command {
                        IoCommand::Write(bytes) => {
                            let result = write_pty(&mut writer, &bytes, linefeed);
                            notify = writer_pending.release(bytes.len());
                            result
                        }
                        IoCommand::Notification(reply) => {
                            write_pty(&mut writer, &reply.bytes, linefeed)
                        }
                        IoCommand::Linefeed(enabled) => {
                            linefeed = enabled;
                            continue;
                        }
                        IoCommand::Compress => {
                            compression_quiet = false;
                            continue;
                        }
                        IoCommand::HostReport(bytes) => write_pty(&mut writer, &bytes, linefeed),
                        IoCommand::Resize { size, reply } => master
                            .resize(size)
                            .map_err(error)
                            .and_then(|()| write_pty(&mut writer, &reply, linefeed)),
                        IoCommand::Close => break,
                    };
                    if let Err(e) = result {
                        writer_wake();
                        let _ = writer_events.send(SessionEvent::Error(e.to_string()));
                        writer_wake();
                        break;
                    }
                    if notify {
                        writer_wake();
                    }
                }
                writer_pending.close();
                writer_notifications.close();
            })?;

        // The slave is still held here; startup failure drops it and releases
        // any reader already waiting for output. No child has been spawned yet.
        let reader = read::Pipeline::spawn(reader)?;
        let read_terminal = terminal.clone();
        let read_input = input.clone();
        let read_events = events_tx.clone();
        let read_pending = pending_input.clone();
        let read_wake = wake.clone();
        let read_restored = restored.clone();
        let read_compression = compression_pending.clone();
        thread::Builder::new()
            .name("rustty-pty-read".into())
            .spawn(move || {
                while let Some((buffer, result)) = reader.recv() {
                    let length = match result {
                        Ok(0) => break,
                        Ok(length) => length,
                        Err(e) => {
                            read_wake();
                            let _ = read_events.send(SessionEvent::Error(e.to_string()));
                            break;
                        }
                    };
                    let (effects, compress) = match read_terminal.lock() {
                        Ok(mut terminal) => {
                            let effects = feed_output(&mut terminal, &buffer[..length]);
                            if let Ok(mut restored) = read_restored.lock()
                                && let Some(output) = restored.as_mut()
                            {
                                let now = Instant::now();
                                let first = *output.first_output.get_or_insert(now);
                                output.last_output = Some(now);
                                if (terminal.screen().cursor.semantic
                                    == rustty_vt::SemanticContent::Input
                                    || first.elapsed() >= Duration::from_secs(1))
                                    && let Err(e) =
                                        finish_restored_output(&mut terminal, &mut restored)
                                {
                                    let _ = read_events.send(SessionEvent::Error(e.to_string()));
                                }
                            }
                            (effects, terminal.scrollback_compression())
                        }
                        Err(_) => break,
                    };
                    if compress {
                        schedule_compression(&read_input, &read_compression);
                    }
                    for effect in effects {
                        match effect {
                            Effect::LinefeedMode(enabled) => {
                                if read_input.send(IoCommand::Linefeed(enabled)).is_err() {
                                    return;
                                }
                            }
                            Effect::Write(bytes) => {
                                // Replies use the same bounded byte budget as user
                                // input. Backpressure cannot silently drop a reply.
                                if let Err(e) = enqueue(&read_input, &read_pending, bytes, true) {
                                    read_wake();
                                    let _ = read_events.send(SessionEvent::Error(e.to_string()));
                                }
                            }
                            // The UI needs ordered title changes to distinguish
                            // working/waiting reports across command boundaries.
                            Effect::WorkingDirectory(_) => {}
                            effect => {
                                read_wake();
                                if read_events.send(SessionEvent::Effect(effect)).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                    reader.recycle(buffer);
                    read_wake();
                }
                if let (Ok(mut terminal), Ok(mut restored)) =
                    (read_terminal.lock(), read_restored.lock())
                    && let Err(e) = finish_restored_output(&mut terminal, &mut restored)
                {
                    let _ = read_events.send(SessionEvent::Error(e.to_string()));
                }
                // The waiter may observe exit before the final PTY report arrives.
                // End transient records only once all remaining output was parsed.
                if let Ok(mut terminal) = read_terminal.lock() {
                    terminal.program_status_exited();
                }
                read_wake();
                let _ = read_events.send(SessionEvent::OutputClosed);
                read_wake();
            })?;

        let session_wake = wake.clone();
        let wait_exited = exited.clone();
        #[cfg(windows)]
        let wait_input = input.clone();
        // Spawn the process only after the I/O workers exist. Its owner never
        // crosses a fallible thread-spawn boundary and always performs the wait.
        thread::Builder::new()
            .name("rustty-pty-wait".into())
            .spawn(move || {
                let started = Instant::now();
                let child = pair.slave.spawn_command(command).map_err(error);
                drop(pair.slave);
                let child = match child {
                    Ok(child) => child,
                    Err(error) => {
                        let _ = started_tx.send(Err(error));
                        return;
                    }
                };
                // If the caller timed out or unwound, its close channel is also
                // disconnected; the child owner still terminates and reaps it.
                let _ = started_tx.send(Ok(()));
                let event = match wait_for_child(child, child_closed) {
                    Ok(status) => SessionEvent::Exited {
                        code: status.exit_code(),
                        signal: status.signal().map(str::to_owned),
                        runtime: started.elapsed(),
                    },
                    Err(e) => SessionEvent::Error(e.to_string()),
                };
                // Unlike a Unix slave, an idle ConPTY stays open after its last
                // process exits. Release the master while the reader still drains
                // its final output, so EOF can reach the host.
                #[cfg(windows)]
                let _ = wait_input.send(IoCommand::Close);
                wait_exited.store(true, Ordering::Release);
                wake();
                let _ = events_tx.send(event);
                wake();
            })?;

        started
            .recv_timeout(Duration::from_secs(5))
            .map_err(|e| match e {
                mpsc::RecvTimeoutError::Timeout => io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out starting terminal process",
                ),
                mpsc::RecvTimeoutError::Disconnected => error("terminal process worker stopped"),
            })??;

        Ok(Self {
            wake: session_wake,
            attached: None,
            shell,
            terminal,
            input,
            events,
            pending_input,
            notification_input,
            compression_pending,
            restored,
            exited,
            close_child: Some(close_child),
            drag: Default::default(),
        })
    }

    pub fn attach_tmuxx(
        connection: &crate::tmuxx::Connection,
        pane: u64,
        wake: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Self> {
        let attached = connection.attach(pane, wake.clone())?;
        let (input, _) = mpsc::channel();
        Ok(Self {
            wake,
            shell: ShellInfo::new(vec!["tmuxx".into()], "attached server pane".into()),
            attached: Some(attached.input),
            terminal: attached.terminal,
            input,
            events: attached.events,
            pending_input: Arc::new(PendingInput::default()),
            notification_input: Arc::new(PendingInput::default()),
            compression_pending: Arc::new(AtomicBool::new(false)),
            restored: Arc::new(Mutex::new(None)),
            exited: attached.exited,
            close_child: None,
            drag: Default::default(),
        })
    }

    pub fn terminal(&self) -> io::Result<MutexGuard<'_, Terminal>> {
        self.terminal
            .lock()
            .map_err(|_| error("terminal worker panicked"))
    }

    /// Retained OSC 7501 metadata for a local child or an attached native pane.
    pub fn program_status(&self) -> io::Result<rustty_vt::program_status::Records> {
        Ok(self.terminal()?.program_status().clone())
    }

    fn schedule_compression(&self) {
        if self.attached.is_none() {
            schedule_compression(&self.input, &self.compression_pending);
        }
    }

    pub fn shell(&self) -> &ShellInfo {
        &self.shell
    }

    /// Decode CWD metadata, using the attached process path when no shell report exists.
    pub fn directory_from_report(&self, report: &str) -> Option<PathBuf> {
        if let Some(attached) = &self.attached {
            if report.is_empty() {
                return self.shell.decode_directory(&attached.current_path()?, true);
            }
            self.shell.decode_directory(report, true)
        } else {
            self.shell.directory_from_report(report)
        }
    }

    pub fn reset_terminal(&self) -> io::Result<()> {
        if self.attached.is_some() {
            return Err(error("reset belongs to the tmuxx pane owner"));
        }
        let mut terminal = self.terminal()?;
        *self.restored.lock().map_err(error)? = None;
        terminal.reset_from_host();
        self.input
            .send(IoCommand::Linefeed(terminal.modes.get(false, 20)))
            .map_err(error)
    }

    pub fn clear_terminal(&self) -> io::Result<Option<bool>> {
        if self.attached.is_some() {
            return Ok(Some(true));
        }
        let mut terminal = self.terminal()?;
        if terminal.is_alternate_screen() {
            return Ok(None);
        }
        *self.restored.lock().map_err(error)? = None;
        Ok(terminal.clear_from_host())
    }

    pub fn write_input(&self, input: &Input) -> io::Result<()> {
        if !self.accepts_input() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if let Some(attached) = &self.attached
            && attached.is_native()
        {
            return attached.write_input(input);
        }
        if let Some(attached) = &self.attached
            && let Input::Mouse(data) | Input::Reply(data) = input
        {
            return attached.write_direct(data);
        }
        if let Input::Reply(data) = input
            && self.attached.is_none()
        {
            return enqueue(&self.input, &self.pending_input, data.clone(), false);
        }
        if let Input::Text(data) | Input::Mouse(data) | Input::Reply(data) = input {
            return self.write_with_status_seen(data, input.acknowledges_program_status());
        }
        let bytes = input.encode(&*self.terminal()?);
        self.write_with_status_seen(&bytes, input.acknowledges_program_status())
    }

    /// Queues the entire input or returns an error without sending any prefix.
    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.write_with_status_seen(bytes, !bytes.is_empty())
    }

    fn write_with_status_seen(&self, bytes: &[u8], seen: bool) -> io::Result<()> {
        if !self.accepts_input() {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if let Some(attached) = &self.attached {
            return attached.write(bytes);
        }
        if bytes.len() > MAX_PENDING_INPUT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "input exceeds the terminal queue budget",
            ));
        }
        let changed = {
            let mut terminal = self.terminal()?;
            let mut restored = self.restored.lock().map_err(error)?;
            if restored
                .as_ref()
                .is_some_and(|output| output.first_output.is_some())
                && finish_restored_output(&mut terminal, &mut restored)?
            {
                self.pending_input
                    .wake_on_release
                    .store(true, Ordering::Release);
            }
            enqueue(&self.input, &self.pending_input, bytes.to_owned(), false)?;
            seen && terminal.program_status_seen()
        };
        if changed {
            (self.wake)();
        }
        Ok(())
    }

    pub fn resize(&self, cols: u16, rows: u16, width_px: u16, height_px: u16) -> io::Result<()> {
        if self.attached.is_some() {
            let mut terminal = self.terminal()?;
            let width = u32::from(terminal.cols) * (u32::from(width_px) / u32::from(cols.max(1)));
            let height = u32::from(terminal.rows) * (u32::from(height_px) / u32::from(rows.max(1)));
            terminal.set_pixel_size(width, height);
            return Ok(());
        }
        let cols = cols.max(1);
        let rows = rows.max(1);
        let size = query::Size {
            columns: cols,
            rows,
            cell_width: u32::from(width_px) / u32::from(cols),
            cell_height: u32::from(height_px) / u32::from(rows),
        };
        let mut terminal = self.terminal()?;
        // A redraw with unchanged host geometry must not undo DECCOLM.
        if terminal.query_defaults.size == Some(size)
            && terminal.width_px == u32::from(width_px)
            && terminal.height_px == u32::from(height_px)
        {
            return Ok(());
        }
        terminal.query_defaults.size = Some(size);
        let effects =
            terminal.resize_with_cell_size(cols, rows, Some((size.cell_width, size.cell_height)));
        terminal.set_pixel_size(width_px.into(), height_px.into());
        terminal.request_scrollback_compression();
        if terminal.scrollback_compression() {
            self.schedule_compression();
        }
        drop(terminal);
        let mut reply = Vec::new();
        for effect in effects {
            if let Effect::Write(bytes) = effect {
                reply.extend(bytes);
            }
        }
        // The owning IO worker writes the small resize report immediately
        // after its resize, without blocking the UI or dropping a protocol
        // reply when the user-input byte budget is full.
        self.input
            .send(IoCommand::Resize {
                size: PtySize {
                    cols,
                    rows,
                    pixel_width: width_px,
                    pixel_height: height_px,
                },
                reply,
            })
            .map_err(error)?;
        Ok(())
    }

    /// Apply actual window state and notify programs subscribed to its changes.
    pub fn set_host_state(
        &self,
        visible: bool,
        focused: bool,
        scheme: query::ColorScheme,
    ) -> io::Result<()> {
        if let Some(attached) = &self.attached {
            return attached.set_host_state(
                visible && focused,
                visible,
                scheme == query::ColorScheme::Dark,
            );
        }
        let mut terminal = self.terminal()?;
        let status_changed = terminal.program_status_focus(visible && focused);
        let mut reply = Vec::new();
        if terminal.query_defaults.color_scheme != Some(scheme) {
            terminal.query_defaults.color_scheme = Some(scheme);
            if terminal.modes.dec(2031) {
                reply.extend(scheme.encode());
            }
        }
        if terminal.visible != visible {
            terminal.visible = visible;
            if terminal.modes.dec(2033) {
                reply.extend(query::visibility(visible));
            }
        }
        if terminal.query_defaults.focused != Some(focused) {
            terminal.query_defaults.focused = Some(focused);
            reply.extend(terminal.encode_focus(focused));
        }
        drop(terminal);
        if status_changed {
            (self.wake)();
        }
        if !reply.is_empty() && !self.has_exited() {
            // Host changes produce at most three small reports. Like resize
            // reports, they must not block the UI on the user-input budget.
            self.input
                .send(IoCommand::HostReport(reply))
                .map_err(error)?;
        }
        Ok(())
    }

    pub fn set_persistent(&self, persistent: bool) -> io::Result<()> {
        self.attached
            .as_ref()
            .ok_or_else(|| error("this pane has no tmuxx owner"))?
            .set_persistent(persistent)
    }

    pub fn reply_clipboard_read(
        &self,
        read: rustty_vt::clipboard::Read,
        result: rustty_vt::clipboard::ReadResult,
    ) -> io::Result<Option<Vec<u8>>> {
        if let Some(attached) = &self.attached {
            attached.host_reply(
                Effect::ClipboardRead(read),
                crate::tmuxx::HostResponse::Read(result),
            )?;
            Ok(None)
        } else {
            Ok(Some(self.terminal()?.reply_clipboard_read(read, result)))
        }
    }
    pub fn reply_clipboard_write(
        &self,
        write: rustty_vt::clipboard::Write,
        result: rustty_vt::clipboard::WriteResult,
    ) -> io::Result<Option<Vec<u8>>> {
        if let Some(attached) = &self.attached {
            attached.host_reply(
                Effect::ClipboardWrite(write),
                crate::tmuxx::HostResponse::Write(result),
            )?;
            Ok(None)
        } else {
            Ok(self.terminal()?.reply_clipboard_write(write, result))
        }
    }

    /// Snapshot the saved display while the fresh shell's startup is being compared.
    pub fn display_screen(&self, terminal: &Terminal) -> io::Result<Screen> {
        let mut restored = self.restored.lock().map_err(error)?;
        let display = if let Some(output) = restored.as_mut() {
            output.history.resize(terminal.cols, terminal.rows);
            &output.history
        } else {
            terminal
        };
        Ok(display.screen().snapshot_viewport())
    }

    pub fn snapshot(&self) -> io::Result<Snapshot> {
        let terminal = self.terminal()?;
        Ok(Snapshot {
            screen: self.display_screen(&terminal)?,
            cols: terminal.cols,
            rows: terminal.rows,
            generation: terminal.generation,
            foreground: terminal.foreground,
            background: terminal.background,
            palette: terminal.palette.clone(),
            cursor_color: terminal.cursor_color,
            title: terminal.title.clone(),
            working_directory: terminal.working_directory.clone(),
        })
    }

    pub fn events(&self) -> impl Iterator<Item = SessionEvent> + '_ {
        self.events.try_iter()
    }
    pub fn has_exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }
    /// A disconnected view keeps its contents without implying that the remote process exited.
    pub fn accepts_input(&self) -> bool {
        !self.has_exited()
            && self
                .attached
                .as_ref()
                .is_none_or(crate::tmuxx::PaneInput::accepts_input)
    }
    /// Request asynchronous termination. The host can close all sessions, then
    /// give their `has_exited` flags a bounded drain period before process exit.
    pub fn close(&self) {
        if let Some(attached) = &self.attached {
            attached.release();
            self.exited.store(true, Ordering::Release);
            return;
        }
        self.pending_input.close();
        self.notification_input.close();
        let _ = self.input.send(IoCommand::Close);
        #[cfg(target_os = "macos")]
        if let Some(close) = &self.close_child {
            let _ = close.shutdown(std::net::Shutdown::Write);
        }
        #[cfg(not(target_os = "macos"))]
        if let Some(close) = &self.close_child {
            let _ = close.send(());
        }
    }
    pub fn apply_config(&self, config: &Config) -> io::Result<()> {
        let mut terminal = self.terminal()?;
        if let Some(attached) = &self.attached {
            attached.set_appearance(config)?;
        }
        terminal.set_limits(scrollback_limits(config));
        terminal.set_scrollback_memory_limit(config.scrollback_limit_bytes);
        apply_appearance(&mut terminal, config);
        if config.scrollback_compression {
            self.schedule_compression();
        }
        self.report_config_color_scheme(terminal)
    }

    /// Update appearance without changing terminal history limits.
    pub fn apply_appearance(&self, config: &Config) -> io::Result<()> {
        let mut terminal = self.terminal()?;
        if let Some(attached) = &self.attached {
            attached.set_appearance(config)?;
        }
        apply_appearance(&mut terminal, config);
        if config.scrollback_compression {
            self.schedule_compression();
        }
        self.report_config_color_scheme(terminal)
    }

    fn report_config_color_scheme(&self, terminal: MutexGuard<'_, Terminal>) -> io::Result<()> {
        // Attached views leave terminal replies to their elected owner.
        let scheme = (self.attached.is_none() && terminal.modes.dec(2031))
            .then_some(terminal.query_defaults.color_scheme)
            .flatten();
        drop(terminal);
        if let Some(scheme) = scheme {
            self.input
                .send(IoCommand::HostReport(scheme.encode()))
                .map_err(error)?;
        }
        Ok(())
    }
}

fn schedule_compression(input: &mpsc::Sender<IoCommand>, pending: &AtomicBool) {
    if !pending.swap(true, Ordering::AcqRel) && input.send(IoCommand::Compress).is_err() {
        pending.store(false, Ordering::Release);
    }
}

fn scrollback_limits(config: &Config) -> ScrollbackLimits {
    ScrollbackLimits {
        bytes: config.scrollback_limit_bytes,
        lines: config.scrollback_limit_lines,
    }
}

fn feed_output(terminal: &mut Terminal, bytes: &[u8]) -> Vec<Effect> {
    let had_title = !terminal.title_bytes().is_empty();
    let mut effects = terminal.feed(bytes);
    // RIS clears the title without a VT host effect. Reconcile at most one
    // missing clear per read, preserving the ordered title/activity effects.
    if terminal.title_bytes().is_empty()
        && effects
            .iter()
            .rev()
            .find_map(|effect| match effect {
                Effect::Title(title) => Some(!title.is_empty()),
                _ => None,
            })
            .unwrap_or(had_title)
    {
        effects.push(Effect::Title(Vec::new()));
    }
    effects
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

fn wait_for_child(
    mut child: Box<dyn Child + Send + Sync>,
    #[cfg(target_os = "macos")] closed: std::os::unix::net::UnixStream,
    #[cfg(not(target_os = "macos"))] closed: mpsc::Receiver<()>,
) -> io::Result<ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            // Even a failed status query must not discard an owned child.
            Err(_) => break,
        }
        #[cfg(target_os = "macos")]
        match wait_for_child_event(child.process_id(), &closed) {
            Ok(true) => {}
            Ok(false) | Err(_) => break,
        }
        // ponytail: other platforms still poll; replace with their native
        // process notifications when desktop support reaches them.
        #[cfg(not(target_os = "macos"))]
        match closed.recv_timeout(Duration::from_millis(50)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    // Closing or failing to register may race with a natural exit. Reap that
    // exit before attempting to signal the process.
    if let Ok(Some(status)) = child.try_wait() {
        return Ok(status);
    }
    // Unlike clone_killer(), the owned portable-pty child escalates SIGHUP to
    // SIGKILL on Unix. Both its grace period and wait stay off the UI thread.
    let _ = child.kill();
    loop {
        match child.wait() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => return result,
        }
    }
}

/// Block until the process exits (true) or its owner requests close (false).
#[cfg(target_os = "macos")]
fn wait_for_child_event(
    pid: Option<u32>,
    closed: &std::os::unix::net::UnixStream,
) -> io::Result<bool> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

    let pid = pid.ok_or_else(|| error("PTY child has no process ID"))?;
    // SAFETY: a successful kqueue call returns a new owned descriptor.
    let fd = unsafe { libc::kqueue() };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let queue = unsafe { OwnedFd::from_raw_fd(fd) };
    if unsafe { libc::fcntl(queue.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let event = |ident, filter, fflags| libc::kevent {
        ident,
        filter,
        flags: libc::EV_ADD | libc::EV_ONESHOT,
        fflags,
        data: 0,
        udata: std::ptr::null_mut(),
    };
    let changes = [
        event(pid as usize, libc::EVFILT_PROC, libc::NOTE_EXIT),
        event(closed.as_raw_fd() as usize, libc::EVFILT_READ, 0),
    ];
    let mut ready = event(0, 0, 0);
    loop {
        // Both filters are installed before blocking, with no timeout. Closing
        // the socket is persistent EOF, including before this registration.
        // SAFETY: the arrays and both descriptors remain live through kevent.
        let count = unsafe {
            libc::kevent(
                queue.as_raw_fd(),
                changes.as_ptr(),
                changes.len() as i32,
                &mut ready,
                1,
                std::ptr::null(),
            )
        };
        let failure = if count < 0 {
            io::Error::last_os_error()
        } else if ready.flags & libc::EV_ERROR != 0 && ready.data != 0 {
            io::Error::from_raw_os_error(ready.data as i32)
        } else if count > 0 {
            return Ok(ready.filter == libc::EVFILT_PROC);
        } else {
            continue;
        };
        if failure.raw_os_error() == Some(libc::ESRCH) {
            // The child exited between try_wait and registering NOTE_EXIT.
            return Ok(true);
        }
        if failure.kind() != io::ErrorKind::Interrupted {
            return Err(failure);
        }
    }
}

struct PendingInput {
    used: Mutex<Option<usize>>,
    available: Condvar,
    wake_on_release: AtomicBool,
}
impl Default for PendingInput {
    fn default() -> Self {
        Self {
            used: Mutex::new(Some(0)),
            available: Condvar::new(),
            wake_on_release: AtomicBool::new(false),
        }
    }
}
impl PendingInput {
    fn reserve(&self, length: usize, wait: bool) -> io::Result<()> {
        self.reserve_with_limit(length, wait, MAX_PENDING_INPUT)
    }
    fn reserve_with_limit(&self, length: usize, wait: bool, limit: usize) -> io::Result<()> {
        if length > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "input exceeds the terminal queue budget",
            ));
        }
        let mut used = self.used.lock().map_err(error)?;
        loop {
            let current = used.ok_or(io::ErrorKind::BrokenPipe)?;
            if current <= limit - length {
                *used = Some(current + length);
                return Ok(());
            }
            if !wait {
                // Arm under the budget lock so a concurrent release cannot miss the retry.
                self.wake_on_release.store(true, Ordering::Release);
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "terminal input queue is full",
                ));
            }
            used = self.available.wait(used).map_err(error)?;
        }
    }
    fn release(&self, length: usize) -> bool {
        let mut notify = false;
        if let Ok(mut used) = self.used.lock()
            && let Some(current) = used.as_mut()
        {
            *current -= length;
            notify = self.wake_on_release.swap(false, Ordering::AcqRel);
        }
        self.available.notify_all();
        notify
    }
    fn close(&self) {
        if let Ok(mut used) = self.used.lock() {
            *used = None;
        }
        self.available.notify_all();
    }
}

fn write_pty(writer: &mut impl Write, bytes: &[u8], linefeed: bool) -> io::Result<()> {
    if !linefeed || !bytes.contains(&b'\r') {
        return writer.write_all(bytes);
    }
    let mut expanded = [0; 8192];
    for chunk in bytes.chunks(expanded.len() / 2) {
        let mut length = 0;
        for &byte in chunk {
            expanded[length] = byte;
            length += 1;
            if byte == b'\r' {
                expanded[length] = b'\n';
                length += 1;
            }
        }
        writer.write_all(&expanded[..length])?;
    }
    Ok(())
}

fn enqueue(
    input: &mpsc::Sender<IoCommand>,
    pending: &PendingInput,
    bytes: Vec<u8>,
    wait: bool,
) -> io::Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    let length = bytes.len();
    pending.reserve(length, wait)?;
    if let Err(e) = input.send(IoCommand::Write(bytes)) {
        pending.release(length);
        return Err(error(e));
    }
    Ok(())
}

pub(crate) fn apply_appearance(terminal: &mut Terminal, config: &Config) {
    apply_appearance_impl(terminal, config, true);
}

pub(crate) fn restore_appearance(terminal: &mut Terminal, config: &Config) {
    apply_appearance_impl(terminal, config, false);
}

fn apply_appearance_impl(terminal: &mut Terminal, config: &Config, reapply_cursor: bool) {
    terminal.set_scrollback_compression(config.scrollback_compression);
    terminal.clipboard_write_limit = config.clipboard_write_limit_bytes.unwrap_or(usize::MAX);
    terminal.title_report = config.title_report;
    let palette: Vec<_> = config
        .palette
        .iter()
        .map(|color| color.to_array())
        .collect();
    let cursor_color = config.cursor_color.and_then(|color| match color {
        TerminalColor::Rgb(color) => Some(color.to_array()),
        _ => None,
    });
    terminal.set_default_colors(
        Some(config.foreground.to_array()),
        Some(config.background.to_array()),
        cursor_color,
        &palette,
    );
    let shape = match config.cursor_style {
        CursorStyle::Bar => CursorShape::Bar,
        CursorStyle::Underline => CursorShape::Underline,
        CursorStyle::BlockHollow => CursorShape::HollowBlock,
        _ => CursorShape::Block,
    };
    // Restoring a snapshot reapplies stored view appearance, not a new host
    // configuration event. Keep application DEC 12 changes when defaults match.
    if reapply_cursor || terminal.default_cursor() != (shape, config.cursor_style_blink) {
        terminal.set_default_cursor(shape, config.cursor_style_blink);
    }
}

fn command(config: &Config, options: &SessionOptions) -> io::Result<(CommandBuilder, ShellInfo)> {
    let selected = options.command.as_ref().or(config.command.as_ref());
    let mut shell = resolve_shell(selected);
    let mut cmd = match selected {
        Some(Command::Direct(args)) => {
            let Some(program) = args.first() else {
                return Err(error("command is empty"));
            };
            let mut cmd = CommandBuilder::new(program);
            cmd.args(&args[1..]);
            cmd
        }
        Some(Command::Shell(text)) => {
            #[cfg(windows)]
            {
                shell.command_text(text)?
            }
            #[cfg(not(windows))]
            {
                let mut cmd = CommandBuilder::new("/bin/sh");
                cmd.args(["-c", text]);
                cmd
            }
        }
        None => {
            #[cfg(windows)]
            {
                let mut cmd = CommandBuilder::new(shell.program());
                cmd.args(&shell.argv[1..]);
                cmd
            }
            #[cfg(not(windows))]
            CommandBuilder::new_default_prog()
        }
    };
    for (key, value) in &config.env {
        cmd.env(key, value);
    }
    #[cfg(not(windows))]
    if selected.is_none() {
        // portable-pty resolves the login shell from the child's environment,
        // which can include an explicit SHELL override in Rustty settings.
        shell = ShellInfo::new(vec![cmd.get_shell()], "system login shell".into());
    }
    if let Some(path) = options
        .working_directory
        .as_ref()
        .or(config.working_directory.as_ref())
    {
        cmd.cwd(path);
    } else if let Ok(home) = crate::app_paths::home_dir() {
        cmd.cwd(home);
    }
    // Programs such as Cargo gate OSC progress on the terminal's identity.
    cmd.env("TERM_PROGRAM", "ghostty");
    cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    cmd.env("COLORTERM", "truecolor");
    cmd.env("TERM", "xterm-256color");
    cmd.env_remove("GHOSTTY_SURFACE_ID");
    if let Some(resources) = &options.resources {
        let shell_resources = shell.path_for_shell(resources)?;
        cmd.env("RUSTTY_RESOURCES_DIR", &shell_resources);
        cmd.env("GHOSTTY_RESOURCES_DIR", &shell_resources);
        let terminfo = resources.join("terminfo");
        if terminfo.is_dir() {
            cmd.env("TERMINFO", shell.path_for_shell(&terminfo)?);
            cmd.env("TERM", "xterm-ghostty");
        }
        if config.shell_integration != ShellIntegration::None && selected.is_none() {
            let shell_program = shell.program().to_owned();
            let shell_name = Path::new(&shell_program)
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            // The inherited Windows command already includes its own flags.
            // Never turn cmd.exe into "cmd.exe -l".
            if cmd.is_default_prog() {
                cmd.get_argv_mut().push(shell_program.clone().into());
                cmd.arg("-l");
            }
            let scripts = resources.join("shell-integration");
            cmd.env("GHOSTTY_SHELL_FEATURES", "cursor:steady,path,title");
            if let Ok(exe) = std::env::current_exe()
                && let Some(parent) = exe.parent()
            {
                cmd.env("GHOSTTY_BIN_DIR", shell.path_for_shell(parent)?);
            }
            match shell_name {
                "bash" if shell.kind() == &ShellKind::GitBash => {
                    if let Err(error) = inject_bash(&mut cmd, &shell, &scripts) {
                        shell.warn(format!("Bash shell integration is unavailable: {error}"));
                    }
                }
                "zsh" if scripts.join("zsh").is_dir() => {
                    if let Some(old) = cmd.get_env("ZDOTDIR").map(ToOwned::to_owned) {
                        cmd.env("GHOSTTY_ZSH_ZDOTDIR", old);
                    }
                    cmd.env("ZDOTDIR", shell.path_for_shell(&scripts.join("zsh"))?);
                }
                "fish" | "nu" | "elvish" => {
                    let old = cmd
                        .get_env("XDG_DATA_DIRS")
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
                    cmd.env("XDG_DATA_DIRS", format!("{}:{old}", scripts.display()));
                    cmd.env("GHOSTTY_SHELL_INTEGRATION_XDG_DIR", &scripts);
                    if shell_name == "nu" {
                        cmd.args(["--execute", "use ghostty *"]);
                    }
                }
                _ => {}
            }
        }
    }
    Ok((cmd, shell))
}

/// Reuse Ghostty's Bash bootstrap, which recreates ordinary startup files before
/// installing its prompt hooks. No user profile is modified.
fn inject_bash(cmd: &mut CommandBuilder, shell: &ShellInfo, scripts: &Path) -> io::Result<()> {
    let script = scripts.join("bash/ghostty.bash");
    if !script.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "bash/ghostty.bash is missing",
        ));
    }
    let mut args = vec![cmd.get_argv()[0].clone(), "--posix".into()];
    let mut inject = String::from("1");
    let mut rcfile = None;
    let mut iter = cmd.get_argv().iter().skip(1);
    while let Some(arg) = iter.next() {
        let value = arg.to_string_lossy();
        match value.as_ref() {
            "--posix" => return Ok(()),
            "--norc" | "--noprofile" => {
                inject.push(' ');
                inject.push_str(&value);
            }
            "--rcfile" | "--init-file" => {
                rcfile = Some(
                    iter.next()
                        .cloned()
                        .ok_or_else(|| error("Bash rcfile option is missing its path"))?,
                );
            }
            "--" | "-" => {
                args.push(arg.clone());
                args.extend(iter.cloned());
                break;
            }
            value if value.starts_with('-') && !value.starts_with("--") && value.contains('c') => {
                return Ok(());
            }
            _ => args.push(arg.clone()),
        }
    }
    // Resolve fallible paths before modifying either arguments or environment.
    let script = shell.path_for_shell(&script)?;
    let histfile = if cmd.get_env("HISTFILE").is_none() {
        let home = cmd
            .get_env("HOME")
            .map(PathBuf::from)
            .map_or_else(crate::app_paths::home_dir, Ok)?;
        Some(shell.path_for_shell(&home.join(".bash_history"))?)
    } else {
        None
    };
    if let Some(previous) = cmd.get_env("ENV").map(ToOwned::to_owned) {
        cmd.env("GHOSTTY_BASH_ENV", previous);
    }
    cmd.env("ENV", script);
    cmd.env("GHOSTTY_BASH_INJECT", inject);
    if let Some(rcfile) = rcfile {
        cmd.env("GHOSTTY_BASH_RCFILE", rcfile);
    }
    if let Some(histfile) = histfile {
        cmd.env("HISTFILE", histfile);
        cmd.env("GHOSTTY_BASH_UNEXPORT_HISTFILE", "1");
    }
    *cmd.get_argv_mut() = args;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn initialize_pty() {
        #[cfg(windows)]
        {
            let resources = std::env::var_os("TMUXX_CONPTY_RESOURCES")
                .expect("TMUXX_CONPTY_RESOURCES must name the verified shipped resources");
            crate::tmuxx::initialize_conpty(Path::new(&resources)).unwrap();
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    #[cfg_attr(
        windows,
        ignore = "requires TMUXX_CONPTY_RESOURCES from a verified bundle; run with --ignored"
    )]
    fn restored_visuals_precede_the_first_child_output() {
        initialize_pty();
        #[cfg(unix)]
        let command = vec!["/bin/sh", "-c", "printf 'fresh child output'"];
        #[cfg(windows)]
        let command = vec!["cmd.exe", "/d", "/q", "/c", "echo fresh child output"];
        let mut terminal = Terminal::new(100, 4, 20);
        terminal.feed(b"original transcript\x1b[?1049hactive TUI\x1b[?2004h");
        let bytes =
            serde_json::to_vec(&rustty_vt::visual::VisualSnapshot::capture(&terminal).unwrap())
                .unwrap();
        Session::validate_visual_state(&bytes).unwrap();
        let session = Session::spawn_restored(
            &Config::default(),
            SessionOptions {
                cols: 100,
                rows: 4,
                command: Some(Command::Direct(
                    command.into_iter().map(Into::into).collect(),
                )),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
            &bytes,
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let terminal = session.terminal().unwrap();
            let mut formatter = terminal.formatter(rustty_vt::formatter::Format::Plain);
            formatter.options.unwrap = true;
            let text = String::from_utf8(formatter.format().unwrap()).unwrap();
            if let Some(fresh) = text.find("fresh child output")
                && text.contains(rustty_vt::visual::RESTORED_MARKER)
            {
                let marker = text
                    .find(rustty_vt::visual::RESTORED_MARKER)
                    .unwrap_or_else(|| panic!("missing restored marker: {text:?}"));
                assert!(text.find("original transcript").unwrap() < marker);
                assert!(text.find("active TUI").unwrap() < marker);
                assert!(marker < fresh);
                assert!(!terminal.is_alternate_screen());
                assert!(!terminal.modes.dec(2004));
                break;
            }
            assert!(Instant::now() < deadline, "missing child output: {text:?}");
            drop(terminal);
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn protocol_replies_do_not_finish_startup_comparison() {
        let mut terminal = Terminal::new(80, 4, 1000);
        terminal.feed(b"partial prompt");
        let mut history = Terminal::new(80, 4, 1000);
        history.feed(b"saved prompt");
        let (input, received) = mpsc::channel();
        let (_, events) = mpsc::channel();
        let session = Session {
            wake: Arc::new(|| {}),
            shell: ShellInfo::new(vec!["test-shell".into()], "test".into()),
            attached: None,
            terminal: Arc::new(Mutex::new(terminal)),
            input,
            events,
            pending_input: Arc::new(PendingInput::default()),
            notification_input: Arc::new(PendingInput::default()),
            compression_pending: Arc::new(AtomicBool::new(false)),
            restored: Arc::new(Mutex::new(Some(RestoredOutput {
                history,
                first_output: Some(Instant::now()),
                last_output: Some(Instant::now()),
            }))),
            exited: Arc::new(AtomicBool::new(false)),
            close_child: None,
            drag: Default::default(),
        };
        session
            .write_input(&Input::Reply(b"reply".to_vec()))
            .unwrap();
        assert!(
            matches!(received.try_recv().unwrap(), IoCommand::Write(bytes) if bytes == b"reply")
        );
        assert!(session.restored.lock().unwrap().is_some());
        assert!(!session.pending_input.release(b"reply".len()));
        session
            .write_input(&Input::Text(b"input".to_vec()))
            .unwrap();
        assert!(session.restored.lock().unwrap().is_none());
        assert!(session.pending_input.release(b"input".len()));
    }

    #[cfg(unix)]
    #[test]
    fn restored_shell_compares_startup_before_accepting_input() {
        for integrated in [false, true] {
            let mut source = Terminal::new(80, 4, 1000);
            source.feed(b"previous command\r\nuser@host> ");
            let bytes =
                serde_json::to_vec(&rustty_vt::visual::VisualSnapshot::capture(&source).unwrap())
                    .unwrap();
            let prefix = if integrated { r"\033]133;A\007" } else { "" };
            let suffix = if integrated { r"\033]133;B\007" } else { "" };
            let command = format!(
                r#"printf '{prefix}\033[32muser@host> \033[0m{suffix}'; IFS= read -r line; printf '\nexecuted: %s\n' "$line""#
            );
            let mut config = Config::default();
            config.shell_integration = ShellIntegration::None;
            let session = Session::spawn_restored(
                &config,
                SessionOptions {
                    cols: 80,
                    rows: 4,
                    command: Some(Command::Direct(vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        command,
                    ])),
                    ..SessionOptions::default()
                },
                Arc::new(|| {}),
                &bytes,
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while session.restored.lock().unwrap().is_some() {
                assert!(
                    Instant::now() < deadline,
                    "startup comparison never settled"
                );
                thread::sleep(Duration::from_millis(10));
            }
            let text = session.terminal().unwrap().plain_text();
            assert!(
                !text.contains(rustty_vt::visual::RESTORED_MARKER),
                "{text:?}"
            );
            assert_eq!(text.matches("user@host>").count(), 1, "{text:?}");
            assert!(text.contains("previous command"), "{text:?}");
            session.write(b"hello\n").unwrap();
            loop {
                let text = session.terminal().unwrap().plain_text();
                if text.contains("executed: hello") {
                    break;
                }
                assert!(Instant::now() < deadline, "shell input failed: {text:?}");
                thread::sleep(Duration::from_millis(10));
            }
        }
    }

    #[test]
    fn bash_bootstrap_preserves_login_flags_environment_and_history() {
        let root =
            std::env::temp_dir().join(format!("rustty-bash-bootstrap-{}", std::process::id()));
        std::fs::create_dir_all(root.join("bash")).unwrap();
        std::fs::write(root.join("bash/ghostty.bash"), "# test resource\n").unwrap();
        let shell = ShellInfo::new(vec!["test-bash".into()], "test".into());
        let mut cmd = CommandBuilder::new("test-bash");
        cmd.args(["-i", "-l", "--norc", "--rcfile", "custom profile"]);
        cmd.env("HOME", &root);
        cmd.env("ENV", "old-env");
        cmd.env_remove("HISTFILE");
        inject_bash(&mut cmd, &shell, &root).unwrap();
        assert_eq!(
            cmd.get_argv(),
            &["test-bash", "--posix", "-i", "-l"].map(std::ffi::OsString::from)
        );
        assert_eq!(cmd.get_env("GHOSTTY_BASH_INJECT").unwrap(), "1 --norc");
        assert_eq!(cmd.get_env("GHOSTTY_BASH_ENV").unwrap(), "old-env");
        assert_eq!(
            cmd.get_env("GHOSTTY_BASH_RCFILE").unwrap(),
            "custom profile"
        );
        assert_eq!(cmd.get_env("HISTFILE").unwrap(), root.join(".bash_history"));
        assert_eq!(cmd.get_env("GHOSTTY_BASH_UNEXPORT_HISTFILE").unwrap(), "1");
        assert_eq!(cmd.get_env("ENV").unwrap(), root.join("bash/ghostty.bash"));
        let mut command = CommandBuilder::new("test-bash");
        command.args(["-ic", "echo command"]);
        let original = command.get_argv().clone();
        inject_bash(&mut command, &shell, &root).unwrap();
        assert_eq!(command.get_argv(), &original);
        assert!(command.get_env("GHOSTTY_BASH_INJECT").is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn initial_background_override_precedes_child_output_and_keeps_theme_reset() {
        let config = Config::default();
        let session = Session::spawn(
            &config,
            SessionOptions {
                command: Some(Command::Direct(vec!["/bin/sleep".into(), "30".into()])),
                background: Some([1, 2, 3]),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        )
        .unwrap();
        assert_eq!(session.snapshot().unwrap().background, [1, 2, 3]);
        session.apply_appearance(&config).unwrap();
        let mut terminal = session.terminal().unwrap();
        assert_eq!(terminal.background, [1, 2, 3]);
        terminal.feed(b"\x1b]11;#040506\x07");
        assert_eq!(terminal.background, [4, 5, 6]);
        terminal.feed(b"\x1b]111\x07");
        assert_eq!(terminal.background, config.background.to_array());
    }

    #[cfg(unix)]
    #[test]
    fn emoji_presentation_keeps_the_background_of_both_cells() {
        for legacy in [false, true] {
            let mut config = Config::default();
            if legacy {
                config.grapheme_width_method = GraphemeWidthMethod::Legacy;
            }
            let default_wide = !legacy;
            let session = Session::spawn(
                &config,
                SessionOptions {
                    command: Some(Command::Direct(vec!["/bin/sleep".into(), "30".into()])),
                    ..SessionOptions::default()
                },
                Arc::new(|| {}),
            )
            .unwrap();
            for (prefix, wide) in [
                ("", default_wide),
                ("\x1b[?2027h", true),
                ("\x1b[?2027l", false),
                ("\x1bc", default_wide),
            ] {
                let mut terminal = session.terminal().unwrap();
                terminal.feed(b"\x1b[0m\x1b[2J\x1b[H");
                terminal.feed(prefix.as_bytes());
                // A TUI skips the second cell of an emoji when positioning its next run.
                terminal.feed("\x1b[30;107m  ✔️\x1b[5G  > selected row\x1b[0m".as_bytes());
                let cells = &terminal.screen().row(0).cells;
                assert_eq!(
                    terminal.screen().row(0).style(3).background,
                    if wide {
                        rustty_vt::Color::Indexed(15)
                    } else {
                        rustty_vt::Color::Default
                    },
                );
                assert_eq!(
                    &*terminal.screen().cell_text(terminal.screen().row(0), 2),
                    "✔️"
                );
                assert_eq!(
                    (cells[2].width(), cells[3].width()),
                    if wide { (2, 0) } else { (1, 1) }
                );
            }
            config.grapheme_width_method = if default_wide {
                GraphemeWidthMethod::Legacy
            } else {
                GraphemeWidthMethod::Unicode
            };
            session.apply_config(&config).unwrap();
            let terminal = session.terminal().unwrap();
            assert_eq!(terminal.modes.get_default(true, 2027), Some(default_wide));
            assert_eq!(terminal.modes.dec(2027), default_wide);
        }
    }

    #[test]
    fn title_reporting_follows_configuration_reload_and_survives_reset() {
        let mut terminal = Terminal::new(10, 2, 0);
        for title_report in [false, true, false] {
            let mut config = Config::default();
            config.title_report = title_report;
            apply_appearance(&mut terminal, &config);
            terminal.feed(b"\x1bc\x1b]2;title\x07");
            let expected = if title_report {
                vec![Effect::Write(b"\x1b]ltitle\x1b\\".to_vec())]
            } else {
                Vec::new()
            };
            assert_eq!(terminal.feed(b"\x1b[21t"), expected);
        }
    }

    #[cfg(unix)]
    #[test]
    fn column_mode_survives_redraw_until_host_geometry_changes() {
        let session = Session::spawn(
            &Config::default(),
            SessionOptions {
                command: Some(Command::Direct(vec!["/bin/sleep".into(), "30".into()])),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        )
        .unwrap();
        session.resize(100, 10, 900, 180).unwrap();
        session.terminal().unwrap().feed(b"\x1b[?40h\x1b[?3h");
        let generation = session.terminal().unwrap().generation;
        session.resize(100, 10, 900, 180).unwrap();
        {
            let mut terminal = session.terminal().unwrap();
            assert_eq!(terminal.cols, 132);
            assert_eq!(terminal.generation, generation);
            assert_eq!(
                terminal.feed(b"\x1b[14t\x1b[16t\x1b[18t\x1b[?2048h"),
                [
                    Effect::Write(b"\x1b[4;180;900t".to_vec()),
                    Effect::Write(b"\x1b[6;18;9t".to_vec()),
                    Effect::Write(b"\x1b[8;10;100t".to_vec()),
                    Effect::Write(b"\x1b[48;10;100;180;900t".to_vec()),
                ]
            );
            terminal.feed(b"\x1b[?3l");
        }
        session.resize(100, 10, 900, 180).unwrap();
        {
            let mut terminal = session.terminal().unwrap();
            assert_eq!(terminal.cols, 80);
            terminal.feed(b"\x1b[?40l");
            assert_eq!(terminal.cols, 100);
            terminal.feed(b"\x1b[?40h\x1b[?3h\x1b[?40h");
            assert_eq!(terminal.cols, 100);
            terminal.feed(b"\x1b[?3h");
        }
        // Even a pixel-only host resize restores the actual window grid.
        session.resize(100, 10, 901, 180).unwrap();
        assert_eq!(session.terminal().unwrap().cols, 100);
        session.terminal().unwrap().feed(b"\x1b[?3h");
        session.resize(90, 11, 810, 198).unwrap();
        let mut terminal = session.terminal().unwrap();
        assert_eq!((terminal.cols, terminal.rows), (90, 11));
        terminal.feed(b"\x1b[?3h\x1b[?40l");
        assert_eq!((terminal.cols, terminal.rows), (90, 11));
    }

    #[cfg(unix)]
    #[test]
    fn linefeed_mode_translates_pty_input_and_keeps_expansion_bounded() {
        let mut output = Vec::new();
        write_pty(&mut output, &vec![b'\r'; 4097], true).unwrap();
        assert_eq!(output, b"\r\n".repeat(4097));

        let session = Session::spawn(
            &Config::default(),
            SessionOptions {
                command: Some(Command::Direct(vec![
                    "/bin/sh".into(), "-c".into(),
                    r"stty raw -echo; printf '\033[20h\033]2;linefeed-on\007'; dd bs=1 count=6 2>/dev/null | od -An -tx1 | tr -d ' \n'; printf '\r\n\033[20l\033]2;linefeed-off\007'; dd bs=1 count=4 2>/dev/null | od -An -tx1 | tr -d ' \n'; printf '\r\n\033]2;linefeed-done\007'".into(),
                ])),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        ).unwrap();
        let wait_for_title = |title: &[u8]| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                for event in session.events() {
                    match event {
                        SessionEvent::Effect(Effect::Title(value)) if value == title => return,
                        SessionEvent::Error(error) => panic!("{error}"),
                        _ => {}
                    }
                }
                assert!(Instant::now() < deadline, "missing title {title:?}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for_title(b"linefeed-on");
        session.write(b"a\rb\r").unwrap();
        wait_for_title(b"linefeed-off");
        assert!(
            session
                .terminal()
                .unwrap()
                .plain_text()
                .contains("610d0a620d0a")
        );
        session.write(b"a\rb\r").unwrap();
        wait_for_title(b"linefeed-done");
        assert!(
            session
                .terminal()
                .unwrap()
                .plain_text()
                .contains("610d620d")
        );
    }

    #[cfg(unix)]
    #[test]
    fn config_reload_reports_current_scheme_without_input_budget_or_duplicates() {
        let mut config = Config::default();
        let session = Session::spawn(
            &config,
            SessionOptions {
                color_scheme: Some(query::ColorScheme::Light),
                command: Some(Command::Direct(vec![
                    "/bin/sh".into(), "-c".into(),
                    r"stty raw -echo; printf 'reload-ready\r\n'; dd bs=1 count=18 2>/dev/null | od -An -tx1 | tr -d ' \n'; stty min 0 time 1; dd bs=64 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n'; printf '\r\nreload-done\r\n'".into(),
                ])),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        ).unwrap();
        let wait_for = |marker: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let text = session.terminal().unwrap().plain_text();
                if text.contains(marker) {
                    return text;
                }
                assert!(Instant::now() < deadline, "missing {marker}: {text:?}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait_for("reload-ready");
        session.terminal().unwrap().modes.set(true, 2031, true);
        *session.pending_input.used.lock().unwrap() = Some(MAX_PENDING_INPUT);
        config.background = crate::config::Rgb::new(1, 2, 3);
        session.apply_config(&config).unwrap();

        // The host resolves the new scheme before applying its changed theme.
        session.terminal().unwrap().query_defaults.color_scheme = Some(query::ColorScheme::Dark);
        session.apply_appearance(&config).unwrap();
        session
            .set_host_state(true, false, query::ColorScheme::Dark)
            .unwrap();
        session.terminal().unwrap().modes.set(true, 2031, false);
        session.apply_config(&config).unwrap();
        {
            let mut terminal = session.terminal().unwrap();
            terminal.query_defaults.color_scheme = None;
            terminal.modes.set(true, 2031, true);
        }
        session.apply_appearance(&config).unwrap();

        let text = wait_for("reload-done");
        assert!(
            text.contains("1b5b3f3939373b326e1b5b3f3939373b316e"),
            "{text:?}"
        );
        assert_eq!(text.matches("1b5b3f393937").count(), 2, "{text:?}");
        assert_eq!(
            *session.pending_input.used.lock().unwrap(),
            Some(MAX_PENDING_INPUT)
        );
    }

    #[cfg(unix)]
    #[test]
    fn host_queries_and_subscribed_changes_reach_the_pty_without_input_budget() {
        let session = Session::spawn(
            &Config::default(),
            SessionOptions {
                color_scheme: Some(query::ColorScheme::Light),
                visible: false,
                command: Some(Command::Direct(vec![
                    "/bin/sh".into(), "-c".into(),
                    r"stty raw -echo; printf '\033[?996n\033[?998n\033[?1004h'; dd bs=1 count=21 2>/dev/null | od -An -tx1 | tr -d ' \n'; printf '\r\nstate-ready\r\n'; dd bs=1 count=21 2>/dev/null | od -An -tx1 | tr -d ' \n'; stty min 0 time 1; dd bs=64 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n'; printf '\r\nstate-done\r\n'".into(),
                ])),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        ).unwrap();
        let wait_for = |marker: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let text = session.terminal().unwrap().plain_text();
                if text.contains(marker) {
                    return text;
                }
                assert!(Instant::now() < deadline, "missing {marker}: {text:?}");
                thread::sleep(Duration::from_millis(5));
            }
        };
        assert!(wait_for("state-ready").contains("1b5b3f3939373b326e1b5b3f3939393b326e1b5b4f"));
        {
            let mut terminal = session.terminal().unwrap();
            terminal.modes.set(true, 2031, true);
            terminal.modes.set(true, 2033, true);
        }
        // A full user-input queue must neither block nor discard host reports.
        *session.pending_input.used.lock().unwrap() = Some(MAX_PENDING_INPUT);
        session
            .set_host_state(true, true, query::ColorScheme::Dark)
            .unwrap();
        session
            .set_host_state(true, true, query::ColorScheme::Dark)
            .unwrap();
        {
            let mut terminal = session.terminal().unwrap();
            terminal.modes.set(true, 2031, false);
            terminal.modes.set(true, 2033, false);
            terminal.modes.set(true, 1004, false);
        }
        session
            .set_host_state(false, false, query::ColorScheme::Light)
            .unwrap();
        let text = wait_for("state-done");
        assert_eq!(
            text.matches("1b5b3f3939373b316e1b5b3f3939393b316e1b5b49")
                .count(),
            1
        );
        assert_eq!(
            text.matches("1b5b3f3939373b326e1b5b3f3939393b326e1b5b4f")
                .count(),
            1
        );
        assert_eq!(
            *session.pending_input.used.lock().unwrap(),
            Some(MAX_PENDING_INPUT)
        );
    }

    #[cfg(unix)]
    #[test]
    fn activity_title_effects_keep_their_order_around_command_boundaries() {
        use rustty_vt::agent;

        let mut stream = b"\x1b]133;C\x07\x1b]0;working\x07".to_vec();
        stream.extend(
            agent::Event::from_json(br#"{"op":"begin","state":"idle"}"#)
                .unwrap()
                .frame()
                .unwrap(),
        );
        stream.extend(
            agent::Event::from_json(br#"{"op":"update","state":"working"}"#)
                .unwrap()
                .frame()
                .unwrap(),
        );
        stream.extend_from_slice(b"\x1b]9;4;1;23\x07");
        stream.extend(agent::Event::End.frame().unwrap());
        stream.extend_from_slice(b"\x1b]133;D;0\x07\x1b]0;ready\x07");
        let escaped: String = stream.iter().map(|byte| format!("\\{byte:03o}")).collect();
        let session = Session::spawn(
            &Config::default(),
            SessionOptions {
                command: Some(Command::Direct(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    format!("printf '{escaped}'"),
                ])),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut effects = Vec::new();
        let mut closed = false;
        while !closed && Instant::now() < deadline {
            for event in session.events() {
                match event {
                    SessionEvent::Effect(Effect::Title(title)) => {
                        effects.push(format!("title:{}", String::from_utf8_lossy(&title)))
                    }
                    SessionEvent::Effect(Effect::CommandStart { .. }) => {
                        effects.push("start".into())
                    }
                    SessionEvent::Effect(Effect::CommandEnd { .. }) => effects.push("end".into()),
                    SessionEvent::Effect(Effect::Progress { state, .. }) => {
                        effects.push(format!("progress:{state}"))
                    }
                    SessionEvent::Effect(Effect::AgentStatus(event)) => effects.push(match event {
                        agent::Event::Begin(_) => "agent:begin".into(),
                        agent::Event::Update(snapshot) => {
                            assert_eq!(snapshot.state, agent::State::Working);
                            "agent:working".into()
                        }
                        agent::Event::End => "agent:end".into(),
                    }),
                    SessionEvent::OutputClosed => closed = true,
                    SessionEvent::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
            if !closed {
                thread::sleep(Duration::from_millis(5));
            }
        }
        assert!(closed, "child did not finish its terminal output");
        assert_eq!(
            effects,
            [
                "start",
                "title:working",
                "agent:begin",
                "agent:working",
                "progress:1",
                "agent:end",
                "end",
                "title:ready"
            ]
        );
    }

    #[test]
    fn reader_reconciles_reset_titles_across_input_batches_without_extra_events() {
        let stream = b"\x1b]133;C\x07\x1b]2;temporary\x07\x1b]133;D;0\x07\x1bc";
        for split in 0..=stream.len() {
            let mut terminal = Terminal::new(20, 2, 0);
            terminal.shell_command_events = true;
            let mut effects = feed_output(&mut terminal, &stream[..split]);
            effects.extend(feed_output(&mut terminal, &stream[split..]));
            assert_eq!(
                effects,
                [
                    Effect::CommandStart { command_line: None },
                    Effect::Title(b"temporary".to_vec()),
                    Effect::CommandEnd { exit_code: Some(0) },
                    Effect::ProgressReset,
                    Effect::Title(Vec::new()),
                ],
                "read split at {split}"
            );
            assert!(terminal.title_bytes().is_empty());
            assert!(feed_output(&mut terminal, b"ordinary output").is_empty());
        }

        let mut terminal = Terminal::new(20, 2, 0);
        assert!(feed_output(&mut terminal, b"initial output").is_empty());
        assert_eq!(
            feed_output(&mut terminal, b"\x1b]2;retained\x07"),
            [Effect::Title(b"retained".to_vec())]
        );
        assert!(feed_output(&mut terminal, b"more output").is_empty());
        assert_eq!(terminal.title_bytes(), b"retained");
        // An explicit empty title already provides the reset's final state.
        assert_eq!(
            feed_output(&mut terminal, b"\x1b]2;\x07\x1bc"),
            [Effect::Title(Vec::new()), Effect::ProgressReset,]
        );
        assert_eq!(
            feed_output(&mut terminal, b"\x1bc"),
            [Effect::ProgressReset]
        );
    }

    #[test]
    fn exec_failure_is_reported_by_spawn() {
        initialize_pty();
        let result = Session::spawn(
            &Config::default(),
            SessionOptions {
                command: Some(Command::Direct(vec![
                    "/rustty-test-does-not-exist/executable".into(),
                ])),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        );
        assert!(
            result.is_err(),
            "exec failure must not return a live session"
        );
    }

    #[cfg(unix)]
    #[test]
    fn closing_or_dropping_session_reaps_a_child_that_ignores_hangup() {
        for explicit_close in [false, true] {
            let session = Session::spawn(
                &Config::default(),
                SessionOptions {
                    command: Some(Command::Direct(vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        "trap '' HUP; printf 'ready:%s:done\\n' \"$$\"; exec /bin/sleep 30".into(),
                    ])),
                    ..SessionOptions::default()
                },
                Arc::new(|| {}),
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            let pid = loop {
                let text = session.terminal().unwrap().plain_text();
                if let Some(pid) = text
                    .lines()
                    .find_map(|line| line.strip_prefix("ready:"))
                    .and_then(|pid| pid.trim().strip_suffix(":done"))
                    .and_then(|pid| pid.parse::<u32>().ok())
                {
                    break pid;
                }
                assert!(Instant::now() < deadline, "child did not become ready");
                thread::sleep(Duration::from_millis(5));
            };
            let exited = session.exited.clone();
            let before_drop = Instant::now();
            let retained = if explicit_close {
                session.close();
                Some(session)
            } else {
                drop(session);
                None
            };
            assert!(before_drop.elapsed() < Duration::from_secs(1));
            let deadline = Instant::now() + Duration::from_secs(3);
            while !exited.load(Ordering::Acquire) && Instant::now() < deadline {
                if let Some(session) = &retained {
                    assert!(session.terminal().unwrap().plain_text().contains("ready:"));
                    session.snapshot().unwrap();
                }
                thread::sleep(Duration::from_millis(5));
            }
            let reaped = exited.load(Ordering::Acquire);
            if !reaped {
                // Clean up even if the regression returns; the PID came from this
                // exact child, which is still owned by the session's waiter.
                let _ = std::process::Command::new("/bin/kill")
                    .args(["-KILL", &pid.to_string()])
                    .status();
            }
            assert!(
                reaped,
                "closing the session did not terminate and reap its child"
            );
            if let Some(session) = retained {
                assert!(session.has_exited());
                assert!(session.terminal().unwrap().plain_text().contains("ready:"));
                session.snapshot().unwrap();
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn idle_child_waiter_checks_status_only_when_woken() {
        use portable_pty::ChildKiller;
        use std::sync::atomic::AtomicUsize;

        #[derive(Debug)]
        struct IdleChild(Arc<AtomicUsize>, mpsc::Sender<()>);
        impl ChildKiller for IdleChild {
            fn kill(&mut self) -> io::Result<()> {
                Ok(())
            }
            fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
                unreachable!("the waiter owns and kills its child")
            }
        }
        impl Child for IdleChild {
            fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
                self.0.fetch_add(1, Ordering::SeqCst);
                let _ = self.1.send(());
                Ok(None)
            }
            fn wait(&mut self) -> io::Result<ExitStatus> {
                Ok(ExitStatus::with_exit_code(0))
            }
            fn process_id(&self) -> Option<u32> {
                // Watch a process that stays alive; the fake kill never signals it.
                Some(std::process::id())
            }
        }

        let checks = Arc::new(AtomicUsize::new(0));
        let (entered, ready) = mpsc::channel();
        let (close, closed) = std::os::unix::net::UnixStream::pair().unwrap();
        let (done, finished) = mpsc::channel();
        let child = IdleChild(checks.clone(), entered);
        thread::spawn(move || done.send(wait_for_child(Box::new(child), closed)).unwrap());
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        thread::sleep(Duration::from_millis(180));
        let idle_checks = checks.load(Ordering::SeqCst);
        drop(close);
        assert!(
            finished
                .recv_timeout(Duration::from_secs(2))
                .unwrap()
                .is_ok()
        );
        assert_eq!(idle_checks, 1, "an idle child must not be polled");
    }

    #[cfg(unix)]
    #[test]
    fn scrollback_compression_config_runs_after_pty_output_and_disarms_when_idle() {
        let mut config = Config::default();
        config.scrollback_compression = false;
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let observed = wakes.clone();
        let session = Session::spawn(&config, SessionOptions {
            rows: 4,
            command: Some(Command::Direct(vec!["/bin/sh".into(), "-c".into(),
                "i=0; while [ $i -lt 2400 ]; do printf 'retained line %04d\\r\\n' $i; i=$((i+1)); done; printf '\\033]2;compression-ready\\007'; exec cat".into()])),
            ..SessionOptions::default()
        }, Arc::new(move || { observed.fetch_add(1, Ordering::Relaxed); })).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.terminal().unwrap().title != "compression-ready" {
            session.events().for_each(drop);
            assert!(Instant::now() < deadline, "child output did not finish");
            thread::sleep(Duration::from_millis(5));
        }
        let before = session.terminal().unwrap().screen().owned_bytes();
        let rows = session.terminal().unwrap().screen().history_len();
        assert!(!session.compression_pending.load(Ordering::Acquire));
        config.scrollback_compression = true;
        session.apply_config(&config).unwrap();
        let mut compressed = false;
        while !compressed || session.compression_pending.load(Ordering::Acquire) {
            compressed = session.terminal().unwrap().screen().owned_bytes() < before / 2;
            assert!(
                Instant::now() < deadline,
                "idle compression did not complete"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(session.terminal().unwrap().screen().history_len(), rows);
        let settled_wakes = wakes.load(Ordering::Relaxed);
        thread::sleep(Duration::from_millis(150));
        assert!(!session.compression_pending.load(Ordering::Acquire));
        assert_eq!(wakes.load(Ordering::Relaxed), settled_wakes);
        session.snapshot().unwrap();
        assert!(!session.compression_pending.load(Ordering::Acquire));
        session.capture_visual_state().unwrap();
        assert!(session.compression_pending.load(Ordering::Acquire));
        while session.compression_pending.load(Ordering::Acquire) {
            assert!(
                Instant::now() < deadline,
                "capture recompression did not finish"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(session.terminal().unwrap().screen().owned_bytes() < before / 2);
        session.write(b"responsive\n").unwrap();
        while !session
            .terminal()
            .unwrap()
            .plain_text()
            .contains("responsive")
        {
            session.events().for_each(drop);
            assert!(
                Instant::now() < deadline,
                "compressed history blocked input"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(session.compression_pending.load(Ordering::Acquire));
        config.scrollback_compression = false;
        session.apply_config(&config).unwrap();
        assert!(!session.terminal().unwrap().scrollback_compression());
    }

    #[test]
    fn configured_scrollback_memory_is_bounded_across_reload_and_reset() {
        initialize_pty();
        let mut config = Config::default();
        config.scrollback_limit_bytes = Some(2 * 1024 * 1024);
        let session = Session::spawn(
            &config,
            SessionOptions {
                rows: 2,
                command: Some(Command::Direct(if cfg!(windows) {
                    vec![
                        "cmd.exe".into(),
                        "/d".into(),
                        "/q".into(),
                        "/c".into(),
                        "pause >nul".into(),
                    ]
                } else {
                    vec!["/bin/sleep".into(), "30".into()]
                })),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        )
        .unwrap();
        let output = b"line\r\n".repeat(1400);
        let before_reload = {
            let mut terminal = session.terminal().unwrap();
            terminal.feed(&output);
            assert!(terminal.screen().history().next().is_some());
            assert!(terminal.screen().history_bytes() <= 2 * 1024 * 1024);
            terminal.screen().history_bytes()
        };

        config.scrollback_limit_bytes = Some(512 * 1024);
        session.apply_config(&config).unwrap();
        let mut terminal = session.terminal().unwrap();
        assert!(terminal.screen().history().next().is_some());
        assert!(terminal.screen().history_bytes() < before_reload);
        assert!(terminal.screen().history_bytes() <= 512 * 1024);
        terminal.feed(b"\x1bc");
        terminal.feed(&output);
        assert!(terminal.screen().history().next().is_some());
        assert!(terminal.screen().history_bytes() <= 512 * 1024);
    }

    #[test]
    fn short_lived_child_is_reaped_and_final_output_drained() {
        initialize_pty();
        let mut config = Config::default();
        config.scrollback_limit_bytes = None;
        config.scrollback_limit_lines = Some(4);
        let before_spawn = Instant::now();
        let session = Session::spawn(
            &config,
            SessionOptions {
                command: Some(Command::Direct(if cfg!(windows) {
                    vec![
                        "cmd.exe".into(),
                        "/d".into(),
                        "/c".into(),
                        "echo rustty-ready & exit 7".into(),
                    ]
                } else {
                    vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        "printf 'rustty-ready'; exit 7".into(),
                    ]
                })),
                ..SessionOptions::default()
            },
            Arc::new(|| {}),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.has_exited() {
            assert!(Instant::now() < deadline, "child did not exit");
            thread::sleep(Duration::from_millis(5));
        }
        let maximum_runtime = before_spawn.elapsed();
        // Simulate an app occupied with other work after the process has exited.
        thread::sleep(Duration::from_millis(300));
        let (mut exited, mut eof) = (false, false);
        while !(exited && eof) {
            assert!(
                Instant::now() < deadline,
                "child did not exit and close its output"
            );
            for event in session.events() {
                match event {
                    SessionEvent::Exited { code, runtime, .. } => {
                        assert_eq!(code, 7);
                        assert!(runtime <= maximum_runtime);
                        exited = true;
                    }
                    SessionEvent::OutputClosed => eof = true,
                    SessionEvent::Error(e) => panic!("{e}"),
                    _ => {}
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        assert!(
            session
                .terminal()
                .unwrap()
                .plain_text()
                .contains("rustty-ready")
        );
        // Shells differ in final newline behavior. Start the scrollback-limit
        // check at the same cursor position after verifying all child output.
        session.terminal().unwrap().reset();
        session
            .terminal()
            .unwrap()
            .feed("\r\nline".repeat(40).as_bytes());
        // Nonzero limits retain at least an initial page. These 17 history
        // rows fit in that page and survive both tiny configured line limits.
        assert_eq!(session.terminal().unwrap().limits().lines, Some(4));
        assert_eq!(session.terminal().unwrap().screen().history_len(), 17);
        config.scrollback_limit_lines = Some(1);
        config.clipboard_write_limit_bytes = Some(17);
        session.apply_config(&config).unwrap();
        assert_eq!(session.terminal().unwrap().limits().lines, Some(1));
        assert_eq!(session.terminal().unwrap().screen().history_len(), 17);
        assert_eq!(session.terminal().unwrap().clipboard_write_limit, 17);
        config.scrollback_limit_bytes = Some(0);
        session.apply_config(&config).unwrap();
        assert!(
            session
                .terminal()
                .unwrap()
                .screen()
                .history()
                .next()
                .is_none()
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_conpty_input_resize_exit_and_close() {
        initialize_pty();
        let config = Config::default();
        let options = || SessionOptions {
            command: Some(Command::Direct(vec![
                "cmd.exe".into(),
                "/d".into(),
                "/q".into(),
            ])),
            ..SessionOptions::default()
        };
        let session = Session::spawn(&config, options(), Arc::new(|| {})).unwrap();
        session.resize(100, 30, 900, 600).unwrap();
        session.write(b"echo rustty-^response\r").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session
            .terminal()
            .unwrap()
            .plain_text()
            .contains("rustty-response")
        {
            assert!(
                Instant::now() < deadline,
                "ConPTY did not return typed input"
            );
            thread::sleep(Duration::from_millis(10));
        }
        {
            let terminal = session.terminal().unwrap();
            assert_eq!((terminal.cols, terminal.rows), (100, 30));
        }
        session.write(b"exit 7\r").unwrap();
        while !session.has_exited() {
            assert!(Instant::now() < deadline, "ConPTY child did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        loop {
            if session
                .events()
                .any(|event| matches!(event, SessionEvent::Exited { code: 7, .. }))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "ConPTY exit status was not delivered"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let session = Session::spawn(&config, options(), Arc::new(|| {})).unwrap();
        session.close();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.has_exited() {
            assert!(
                Instant::now() < deadline,
                "closing the session did not reap its child"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn backpressure_rejects_an_entire_write_without_partial_delivery() {
        let (sender, receiver) = mpsc::channel();
        let pending = PendingInput {
            used: Mutex::new(Some(MAX_PENDING_INPUT - 1)),
            ..PendingInput::default()
        };
        assert_eq!(
            enqueue(&sender, &pending, b"ab".to_vec(), false)
                .unwrap_err()
                .kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(receiver.try_recv().is_err());
        assert_eq!(*pending.used.lock().unwrap(), Some(MAX_PENDING_INPUT - 1));
        enqueue(&sender, &pending, b"x".to_vec(), false).unwrap();
        assert!(matches!(receiver.try_recv(), Ok(IoCommand::Write(bytes)) if bytes == b"x"));
    }

    #[test]
    fn input_budget_only_notifies_the_host_after_backpressure() {
        let pending = PendingInput::default();
        pending.reserve(1, false).unwrap();
        assert!(!pending.release(1));
        pending.reserve(MAX_PENDING_INPUT, false).unwrap();
        for _ in 0..2 {
            assert_eq!(
                pending.reserve(1, false).unwrap_err().kind(),
                io::ErrorKind::WouldBlock
            );
            assert!(pending.release(1));
            pending.reserve(1, false).unwrap();
        }
        assert!(!pending.release(MAX_PENDING_INPUT));
        pending.close();
        assert_eq!(
            pending.reserve(1, false).unwrap_err().kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[cfg(unix)]
    #[test]
    fn quiet_mouse_writes_do_not_wake_the_host() {
        let (wake, wakes) = mpsc::channel();
        let session = Session::spawn(
            &Config::default(),
            SessionOptions {
                command: Some(Command::Direct(vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    "stty raw -echo; printf ready; exec cat >/dev/null".into(),
                ])),
                ..SessionOptions::default()
            },
            Arc::new(move || {
                let _ = wake.send(());
            }),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !session.terminal().unwrap().plain_text().contains("ready") {
            assert!(Instant::now() < deadline, "silent PTY did not become ready");
            wakes.recv_timeout(Duration::from_secs(1)).unwrap();
        }
        while wakes.recv_timeout(Duration::from_millis(20)).is_ok() {
            assert!(Instant::now() < deadline, "silent PTY kept waking the host");
        }
        for _ in 0..256 {
            session
                .write_input(&Input::Mouse(b"\x1b[<35;1;1M".to_vec()))
                .unwrap();
        }
        while *session.pending_input.used.lock().unwrap() != Some(0) {
            assert!(Instant::now() < deadline, "mouse writes did not drain");
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            wakes.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout),
            "completed mouse writes woke the host without output or backpressure"
        );
        session.resize(81, 25, 810, 500).unwrap();
        wakes.recv_timeout(Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn protocol_reply_waits_for_budget_instead_of_being_dropped() {
        let (sender, receiver) = mpsc::channel();
        let pending = Arc::new(PendingInput {
            used: Mutex::new(Some(MAX_PENDING_INPUT)),
            ..PendingInput::default()
        });
        let producer_pending = pending.clone();
        let producer =
            thread::spawn(move || enqueue(&sender, &producer_pending, b"reply".to_vec(), true));
        assert!(receiver.recv_timeout(Duration::from_millis(20)).is_err());
        assert!(!pending.release(5));
        assert!(
            matches!(receiver.recv_timeout(Duration::from_secs(2)), Ok(IoCommand::Write(bytes)) if bytes == b"reply")
        );
        producer.join().unwrap().unwrap();
    }

    #[test]
    fn program_status_local_acknowledges_only_accepted_user_input_and_focus_edges() {
        use rustty_vt::{Key, KeyAction, KeyEvent};
        let (input, received) = mpsc::channel();
        let (_, events) = mpsc::channel();
        let wakes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let wake_counter = wakes.clone();
        let mut terminal = Terminal::new(20, 4, 0);
        terminal.program_status_events = true;
        terminal.program_status_focus(true);
        terminal.feed(b"\x1b]7501;state=done:id=result\x07");
        let session = Session {
            wake: Arc::new(move || {
                wake_counter.fetch_add(1, Ordering::Relaxed);
            }),
            shell: ShellInfo::new(vec!["test-shell".into()], "test".into()),
            attached: None,
            terminal: Arc::new(Mutex::new(terminal)),
            input,
            events,
            pending_input: Arc::new(PendingInput::default()),
            notification_input: Arc::new(PendingInput::default()),
            compression_pending: Arc::new(AtomicBool::new(false)),
            restored: Arc::new(Mutex::new(None)),
            exited: Arc::new(AtomicBool::new(false)),
            close_child: None,
            drag: Default::default(),
        };
        let key = |event| Input::Key {
            event,
            options: Default::default(),
        };
        let mut release = KeyEvent::new(Key::Enter);
        release.action = KeyAction::Release;
        let mut composing = KeyEvent::new(Key::Char('a'));
        composing.composing = true;
        for input in [
            Input::Reply(b"r".to_vec()),
            Input::Mouse(b"m".to_vec()),
            Input::Paste(b"p".to_vec()),
            Input::Text(Vec::new()),
            key(KeyEvent::new(Key::Shift)),
            key(KeyEvent::new(Key::CapsLock)),
            key(release),
            key(composing),
        ] {
            session.write_input(&input).unwrap();
            assert_eq!(session.program_status().unwrap().len(), 1);
        }
        for item in received.try_iter() {
            if let IoCommand::Write(bytes) = item {
                session.pending_input.release(bytes.len());
            }
        }
        *session.pending_input.used.lock().unwrap() = Some(MAX_PENDING_INPUT);
        assert!(
            session
                .write_input(&key(KeyEvent::new(Key::Enter)))
                .is_err()
        );
        assert_eq!(session.program_status().unwrap().len(), 1);
        *session.pending_input.used.lock().unwrap() = Some(0);
        session
            .write_input(&key(KeyEvent::new(Key::Enter)))
            .unwrap();
        assert!(session.program_status().unwrap().is_empty());
        assert_eq!(wakes.load(Ordering::Relaxed), 1);
        session
            .terminal()
            .unwrap()
            .feed(b"\x1b]7501;state=error\x07");
        session
            .set_host_state(true, true, query::ColorScheme::Dark)
            .unwrap();
        assert_eq!(session.program_status().unwrap().len(), 1);
        session
            .set_host_state(false, true, query::ColorScheme::Dark)
            .unwrap();
        assert_eq!(session.program_status().unwrap().len(), 1);
        session
            .set_host_state(true, true, query::ColorScheme::Dark)
            .unwrap();
        assert!(session.program_status().unwrap().is_empty());
        assert_eq!(wakes.load(Ordering::Relaxed), 2);
        session
            .terminal()
            .unwrap()
            .feed(b"\x1b]7501;state=done\x07");
        session.write_input(&Input::Text(b"text".to_vec())).unwrap();
        assert!(session.program_status().unwrap().is_empty());

        session
            .set_host_state(false, false, query::ColorScheme::Dark)
            .unwrap();
        session
            .terminal()
            .unwrap()
            .feed(b"\x1b[?1004h\x1b]7501;state=done\x07");
        session.exited.store(true, Ordering::Release);
        drop(received);
        session
            .set_host_state(true, true, query::ColorScheme::Dark)
            .unwrap();
        assert!(session.program_status().unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn program_status_local_query_and_final_reports_follow_drained_pty_exit() {
        let script = r#"import os,tty
 tty.setraw(0)
 os.write(1,b'\x1b]7501;?\x1b\\')
 reply=b''
 while not reply.endswith(b'\x1b\\'): reply+=os.read(0,1)
 assert reply==b'\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\',reply
 os.write(1,b'\x1b]7501;state=working:id=w\x07\x1b]7501;state=done:id=d:title=RG9uZQ\x07\x1b]7501;state=blocked:id=last\x07')
 "#.replace("\n ", "\n");
        let session = Session::spawn(
            &Config::default(),
            SessionOptions {
                command: Some(Command::Direct(vec!["python3".into(), "-c".into(), script])),
                focused: true,
                ..Default::default()
            },
            Arc::new(|| {}),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut exited, mut closed) = (false, false);
        while !(exited && closed) {
            for event in session.events() {
                match event {
                    SessionEvent::Exited { code, .. } => {
                        assert_eq!(code, 0, "{}", session.terminal().unwrap().plain_text());
                        exited = true;
                    }
                    SessionEvent::OutputClosed => closed = true,
                    SessionEvent::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
            assert!(Instant::now() < deadline, "status child did not exit");
            thread::sleep(Duration::from_millis(2));
        }
        let records = session.program_status().unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records.get(Some("d")).unwrap().title, "Done");
    }

    #[cfg(unix)]
    #[test]
    fn bulk_pty_tail_keeps_effects_and_status_before_output_closed() {
        let script = r#"import os,tty
 tty.setraw(0)
 def write(data):
     while data: data=data[os.write(1,data):]
 for i in range(8):
     write(bytes([65+i])*32768+b'\x1b]2;batch-'+str(i).encode()+b'\x07')
 write(b'\r\nFINAL-PTY-TAIL\r\n\x1b[6n')
 reply=b''
 while not reply.endswith(b'R'): reply+=os.read(0,1)
 assert reply==b'\x1b[24;1R',reply
 write(b'\x1b]7501;state=working:id=w\x07\x1b]7501;state=done:id=d:title=RG9uZQ\x07\x1b]7501;state=blocked:id=last\x07')
 "#.replace("\n ", "\n");
        let session = Session::spawn(
            &Config::default(),
            SessionOptions {
                command: Some(Command::Direct(vec!["python3".into(), "-c".into(), script])),
                ..Default::default()
            },
            Arc::new(|| {}),
        )
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let (mut exited, mut closed) = (false, false);
        let mut titles = Vec::new();
        while !(exited && closed) {
            for event in session.events() {
                match event {
                    SessionEvent::Effect(Effect::Title(title)) => titles.push(title),
                    SessionEvent::Exited { code, .. } => {
                        assert_eq!(code, 0);
                        exited = true;
                    }
                    SessionEvent::OutputClosed => {
                        assert_eq!(
                            titles,
                            (0..8)
                                .map(|i| format!("batch-{i}").into_bytes())
                                .collect::<Vec<_>>()
                        );
                        assert!(
                            session
                                .terminal()
                                .unwrap()
                                .plain_text()
                                .contains("FINAL-PTY-TAIL")
                        );
                        let records = session.program_status().unwrap();
                        assert_eq!(records.len(), 1);
                        assert_eq!(records.get(Some("d")).unwrap().title, "Done");
                        closed = true;
                    }
                    SessionEvent::Error(error) => panic!("{error}"),
                    _ => {}
                }
            }
            assert!(
                Instant::now() < deadline,
                "large final PTY tail did not drain"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }
}
