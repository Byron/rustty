//! Windows 11 desktop integration. All HWND/COM ownership stays on the event thread.
use ::windows::{
    Foundation::TypedEventHandler,
    UI::ViewManagement::{UIColorType, UISettings},
    Win32::{
        Foundation::*,
        Graphics::{
            Dwm::{DWM_BB_BLURREGION, DWM_BB_ENABLE, DWM_BLURBEHIND, DwmEnableBlurBehindWindow},
            Gdi::{CreateRectRgn, DeleteObject, ScreenToClient},
        },
        Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom},
        System::{
            Registry::*,
            WinRT::{RO_INIT_SINGLETHREADED, RoInitialize, RoUninitialize},
        },
        UI::{Input::KeyboardAndMouse::GetDoubleClickTime, Shell::*, WindowsAndMessaging::*},
    },
    core::{HRESULT, PCWSTR, w},
};
use rustty::config::{Action, Config, KeyBinding};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::{OsStr, OsString},
    io,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};
use winit::{
    event_loop::EventLoopBuilder,
    raw_window_handle::{HasWindowHandle, RawWindowHandle},
    window::{Theme, Window, WindowId, WindowLevel},
};

mod clipboard;
mod conpty;
mod drag;
mod keys;
mod menu;
mod notifications;
mod quick;

pub use conpty::initialize as initialize_terminal_runtime;

pub const APP_USER_MODEL_ID: &str = "app.rustty";
pub const TOAST_ACTIVATOR_CLSID: &str = "{9CB270BB-CC8F-4C71-ACF2-4D632A9A7E26}";

#[derive(Clone, Debug)]
pub enum PlatformEvent {
    Action(Action),
    DumpSessions,
    AppearanceChanged,
    Tmuxx(crate::tmuxx_menu::Command),
    GlobalHotkey(KeyBinding),
    NotificationClicked(u64),
    TuiNotification {
        token: u64,
        event: super::TuiNotificationEvent,
    },
    TuiNotificationsAlive {
        token: u64,
        alive: Vec<u64>,
    },
}
type EventSink = Arc<dyn Fn(PlatformEvent) + Send + Sync>;

/// Install before building Winit's event loop. The handler only consumes menu accelerators.
pub fn configure_event_loop<T>(builder: &mut EventLoopBuilder<T>) {
    use winit::platform::windows::EventLoopBuilderExtWindows;
    builder.with_msg_hook(menu::message_hook);
}

/// Handle Windows COM's -Embedding launch without starting a terminal session.
pub fn run_toast_activator() -> Result<(), String> {
    notifications::run_toast_activator()
}

pub struct Platform {
    menu: menu::NativeMenu,
    keys: keys::GlobalKeys,
    notifications: notifications::Notifications,
    quick: RefCell<HashMap<WindowId, quick::QuickWindow>>,
    windows: RefCell<HashMap<WindowId, (isize, bool)>>,
    selection: RefCell<Vec<clipboard::Content>>,
    badge: RefCell<usize>,
    _appearance: AppearanceObserver,
    _runtime: Runtime,
}

// Winit suppresses ThemeChanged for explicit window themes; observe the OS independently.
struct AppearanceObserver {
    settings: UISettings,
    token: i64,
}
impl AppearanceObserver {
    fn new(callback: EventSink) -> Result<Self, String> {
        let settings = UISettings::new().map_err(err)?;
        let token = settings
            .ColorValuesChanged(&TypedEventHandler::new(move |_, _| {
                // WinRT may call from another thread; only enqueue work for the event loop.
                callback(PlatformEvent::AppearanceChanged);
                Ok(())
            }))
            .map_err(err)?;
        Ok(Self { settings, token })
    }
}
impl Drop for AppearanceObserver {
    fn drop(&mut self) {
        let _ = self.settings.RemoveColorValuesChanged(self.token);
    }
}

// This field is declared last so COM-dependent fields are dropped first.
struct Runtime(bool);
impl Drop for Runtime {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                RoUninitialize();
            }
        }
    }
}

impl Platform {
    pub fn install_drag_handler(window: &Window, handler: super::DragHandler) {
        drag::install(window, handler);
    }

    pub fn update_drag_registration(_window: &Window, _mimes: &[Vec<u8>]) {
        // IDataObject advertises exact registered formats without destination registration.
    }

    pub fn option_pressed() -> bool {
        use ::windows::Win32::UI::Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_CONTROL, VK_MENU,
        };
        // AltGr also sets Control and must not request a session dump.
        unsafe {
            GetAsyncKeyState(VK_MENU.0.into()) < 0 && GetAsyncKeyState(VK_CONTROL.0.into()) >= 0
        }
    }

    /// Used when quitting without a terminal window available to host the dialog.
    pub fn confirm_quit_dump(checked: bool, error: Option<&str>) -> Result<Option<bool>, String> {
        use ::windows::Win32::UI::Controls::{
            TASKDIALOG_BUTTON, TASKDIALOG_FLAGS, TASKDIALOGCONFIG, TDCBF_CANCEL_BUTTON,
            TDF_VERIFICATION_FLAG_CHECKED, TaskDialogIndirect,
        };
        let message = wide(OsStr::new(
            error.unwrap_or("Saved sessions can be imported when Rustty starts again."),
        ));
        let quit = TASKDIALOG_BUTTON {
            nButtonID: IDOK.0,
            pszButtonText: w!("Quit"),
        };
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            dwFlags: if checked {
                TDF_VERIFICATION_FLAG_CHECKED
            } else {
                TASKDIALOG_FLAGS::default()
            },
            dwCommonButtons: TDCBF_CANCEL_BUTTON,
            pszWindowTitle: w!("Rustty"),
            pszMainInstruction: w!("Save session state before quitting?"),
            pszContent: PCWSTR(message.as_ptr()),
            pszVerificationText: w!("Save session state for a future Rustty instance"),
            cButtons: 1,
            pButtons: &quit,
            nDefaultButton: IDOK.0,
            ..Default::default()
        };
        let mut button = 0;
        let mut checked = ::windows::core::BOOL::default();
        unsafe { TaskDialogIndirect(&config, Some(&mut button), None, Some(&mut checked)) }
            .map_err(err)?;
        Ok((button == IDOK.0).then(|| checked.as_bool()))
    }

    pub fn double_click_interval() -> Duration {
        Duration::from_millis(u64::from(unsafe { GetDoubleClickTime() }))
    }

    pub fn new(callback: EventSink, config: &Config) -> Result<Self, String> {
        // Winit's OLE drag/drop uses STA too. Balance only our successful initialization.
        let runtime = Runtime(unsafe { RoInitialize(RO_INIT_SINGLETHREADED) }.is_ok());
        unsafe { SetCurrentProcessExplicitAppUserModelID(w!("app.rustty")) }.map_err(err)?;
        let mut platform = Self {
            menu: menu::NativeMenu::new(callback.clone())?,
            keys: keys::GlobalKeys::new(callback.clone())?,
            notifications: notifications::Notifications::new(callback.clone())?,
            _appearance: AppearanceObserver::new(callback)?,
            quick: RefCell::default(),
            windows: RefCell::default(),
            selection: RefCell::default(),
            badge: RefCell::new(0),
            _runtime: runtime,
        };
        platform.update_config(config)?;
        Ok(platform)
    }

    pub fn set_stream_deck_connected(&mut self, connected: bool) -> Result<(), String> {
        self.menu.set_stream_deck_connected(connected)
    }

    pub fn set_tmuxx_menu(&mut self, entries: Vec<crate::tmuxx_menu::Entry>) -> Result<(), String> {
        self.menu.set_tmuxx_menu(entries)
    }

    pub fn update_config(&mut self, config: &Config) -> Result<(), String> {
        self.menu.update(config)?;
        self.keys.update(config);
        Ok(())
    }

    pub fn secure_random(bytes: &mut [u8]) -> io::Result<()> {
        unsafe { BCryptGenRandom(None, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
            .ok()
            .map_err(io::Error::other)
    }

    pub fn cursor_position(window: &Window) -> Result<[f32; 2], String> {
        let mut point = POINT::default();
        unsafe {
            GetCursorPos(&mut point).map_err(|error| format!("GetCursorPos: {error}"))?;
            ScreenToClient(hwnd(window)?, &mut point)
                .ok()
                .map_err(|error| format!("ScreenToClient: {error}"))?;
        }
        let scale = window.scale_factor() as f32;
        Ok([point.x as f32 / scale, point.y as f32 / scale])
    }

    pub fn window_diagnostics(window: &Window) -> Result<String, String> {
        let hwnd = hwnd(window)?;
        let mut rect = RECT::default();
        unsafe {
            GetWindowRect(hwnd, &mut rect).map_err(err)?;
            Ok(format!(
                "visible={}, foreground={}, minimized={}, rect={rect:?}, scale={}",
                IsWindowVisible(hwnd).as_bool(),
                GetForegroundWindow() == hwnd,
                IsIconic(hwnd).as_bool(),
                window.scale_factor()
            ))
        }
    }

    pub fn system_theme() -> Option<Theme> {
        let mut light = 1u32;
        let mut len = 4u32;
        let result = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                w!("AppsUseLightTheme"),
                RRF_RT_REG_DWORD,
                None,
                Some((&mut light as *mut u32).cast()),
                Some(&mut len),
            )
        };
        (result == ERROR_SUCCESS).then_some(if light == 0 {
            Theme::Dark
        } else {
            Theme::Light
        })
    }

    pub fn accent_color(&self) -> Option<[u8; 3]> {
        let color = UISettings::new()
            .ok()?
            .GetColorValue(UIColorType::Accent)
            .ok()?;
        Some([color.R, color.G, color.B])
    }

    pub fn configure_outliner(&self, window: &Window) -> Result<(), String> {
        let native = hwnd(window)?;
        // Keep the utility out of Alt-Tab without attaching the terminal menu.
        unsafe {
            let style = GetWindowLongPtrW(native, GWL_EXSTYLE) as u32;
            SetWindowLongPtrW(
                native,
                GWL_EXSTYLE,
                ((style | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0) as isize,
            );
            SetWindowPos(
                native,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            )
            .map_err(err)?;
        }
        Ok(())
    }

    pub fn set_outliner_keep_open(window: &Window, keep_open: bool) -> Result<(), String> {
        window.set_window_level(if keep_open {
            WindowLevel::Normal
        } else {
            WindowLevel::AlwaysOnTop
        });
        Ok(())
    }

    pub fn set_window_theme(&self, window: &Window, theme: Theme) -> Result<(), String> {
        window.set_theme(Some(theme));
        if let Some((native, false)) = self.windows.borrow().get(&window.id()) {
            self.menu.set_theme(HWND(*native as *mut _), theme)?;
        }
        Ok(())
    }

    pub fn configure_window(
        &self,
        window: &Window,
        quick: bool,
        config: &Config,
    ) -> Result<(), String> {
        let native = hwnd(window)?;
        let transparent = config.background_opacity < 1.0;
        window.set_transparent(transparent);
        // Winit only establishes the DWM backing at window creation; its setter
        // changes window flags without updating DWM. Keep the actual backing
        // in sync on reload, and leave opaque windows out of alpha composition.
        set_transparent(native, transparent)?;
        let new = self
            .windows
            .borrow_mut()
            .insert(window.id(), (native.0 as isize, quick))
            .is_none();
        if quick {
            unsafe {
                let style = GetWindowLongPtrW(native, GWL_EXSTYLE) as u32;
                SetWindowLongPtrW(
                    native,
                    GWL_EXSTYLE,
                    ((style | WS_EX_TOOLWINDOW.0) & !WS_EX_APPWINDOW.0) as isize,
                );
                SetWindowPos(
                    native,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                )
                .map_err(err)?;
            }
        } else if new {
            // Winit creates the requested client area before a menu is attached.
            // Preserve it so each restored window does not lose a menu's height.
            let client_size = window.inner_size();
            self.menu.attach(native)?;
            let _ = window.request_inner_size(client_size);
            self.notifications.set_badge(native, *self.badge.borrow());
        }
        if !quick {
            unsafe { DrawMenuBar(native) }.map_err(err)?;
        }
        Ok(())
    }

    pub fn quick_terminal_frame(
        &self,
        config: &Config,
        saved_size: Option<[f64; 2]>,
    ) -> Option<[f64; 4]> {
        quick::frame(config, saved_size)
    }
    pub fn quick_terminal_saved_frame(&self, window: &Window) -> Result<[f64; 4], String> {
        if let Some(state) = self.quick.borrow().get(&window.id()) {
            state.saved_frame()
        } else {
            quick::saved_frame(hwnd(window)?)
        }
    }
    pub fn show_quick(&self, window: &Window, config: &Config) -> Result<(), String> {
        self.show_quick_with_activation(window, config, true)
    }
    pub fn preview_window(
        &self,
        window: &Window,
        quick: bool,
        config: &Config,
    ) -> Result<(), String> {
        let native = hwnd(window)?;
        let foreground = unsafe { GetForegroundWindow() };
        if quick {
            self.show_quick_with_activation(window, config, false)?;
        } else {
            unsafe {
                let _ = ShowWindow(
                    native,
                    if IsIconic(native).as_bool() {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_SHOWNA
                    },
                );
            }
        }
        unsafe {
            SetWindowPos(
                native,
                Some(if quick && !foreground.0.is_null() {
                    foreground
                } else {
                    HWND_TOP
                }),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
            .map_err(err)?;
        }
        Ok(())
    }
    fn show_quick_with_activation(
        &self,
        window: &Window,
        config: &Config,
        activate: bool,
    ) -> Result<(), String> {
        let native = hwnd(window)?;
        let mut states = self.quick.borrow_mut();
        states
            .entry(window.id())
            .or_insert_with(|| quick::QuickWindow::new(native))
            .show(config, activate)
    }
    pub fn hide_quick(
        &self,
        window: &Window,
        restore_focus: bool,
        config: &Config,
    ) -> Result<(), String> {
        let native = hwnd(window)?;
        self.quick
            .borrow_mut()
            .entry(window.id())
            .or_insert_with(|| quick::QuickWindow::new(native))
            .hide(restore_focus, config)
    }
    pub fn quick_resigned_focus(&self, window: &Window, was_focused: bool) -> Result<bool, String> {
        let lost = was_focused && unsafe { GetForegroundWindow() } != hwnd(window)?;
        if lost && let Some(state) = self.quick.borrow_mut().get_mut(&window.id()) {
            state.resigned_focus();
        }
        Ok(lost)
    }
    pub fn tick(&self) {
        for state in self.quick.borrow_mut().values_mut() {
            state.tick();
        }
    }
    pub fn next_deadline(&self) -> Option<Instant> {
        self.quick
            .borrow()
            .values()
            .filter_map(quick::QuickWindow::next_deadline)
            .min()
    }
    pub fn forget_window(&self, window: &Window) {
        self.quick.borrow_mut().remove(&window.id());
        if let Some((native, quick)) = self.windows.borrow_mut().remove(&window.id())
            && !quick
        {
            self.menu.detach(HWND(native as _));
        }
    }

    pub fn clipboard_read(&self, request: &clipboard::Read) -> clipboard::ReadResult {
        clipboard::read(request, &self.selection)
    }
    pub fn clipboard_write(&self, request: &clipboard::Write) -> clipboard::WriteResult {
        // A live owner is required before EmptyClipboard/SetClipboardData.
        let owner = self
            .windows
            .borrow()
            .values()
            .next()
            .map(|(handle, _)| HWND(*handle as _));
        clipboard::write(request, &self.selection, owner)
    }
    pub fn notify(&self, pane: u64, title: &str, body: &str) -> Result<(), String> {
        self.notifications.notify(pane, title, body)
    }
    pub fn clear_notifications(&self, pane: u64) {
        self.notifications.clear(pane);
    }

    pub fn notify_tui(
        &self,
        token: u64,
        message: &rustty::vt::notification::Message,
    ) -> Result<(), String> {
        self.notifications.notify_tui(token, message)
    }

    pub fn close_tui(&self, token: u64) {
        self.notifications.close_tui(token);
    }

    pub fn query_tui_alive(&self, token: u64, tokens: &[u64]) -> Result<(), String> {
        self.notifications.query_tui_alive(token, tokens)
    }
    pub fn set_badge(&self, count: usize) {
        *self.badge.borrow_mut() = count;
        for &(native, quick) in self.windows.borrow().values() {
            if !quick {
                self.notifications.set_badge(HWND(native as _), count);
            }
        }
    }
    pub fn open_url(
        &self,
        target: &str,
        cwd: &Path,
        _approved: bool,
    ) -> Result<Option<String>, String> {
        shell_open(&link_target(target, cwd)?, w!("open"))?;
        Ok(None)
    }
    pub fn open_config(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(err)?;
        }
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(_) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
            Err(error) => return Err(error.to_string()),
        }
        self.open_text_file(path)
    }

    pub fn open_text_file(&self, path: &Path) -> Result<(), String> {
        shell_open(path.as_os_str(), w!("edit")).or_else(|_| {
            std::process::Command::new("notepad.exe")
                .arg(path)
                .spawn()
                .map(|_| ())
                .map_err(err)
        })
    }
    pub fn choose_layout_path(&self) -> Result<Option<PathBuf>, String> {
        use ::windows::Win32::System::Com::{
            CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree,
        };
        unsafe {
            let dialog: IFileOpenDialog =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(err)?;
            dialog.SetTitle(w!("Import Saved Layout")).map_err(err)?;
            dialog
                .SetFileTypes(&[Common::COMDLG_FILTERSPEC {
                    pszName: w!("Rustty workspace (*.json)"),
                    pszSpec: w!("*.json"),
                }])
                .map_err(err)?;
            dialog
                .SetOptions(FOS_FILEMUSTEXIST | FOS_PATHMUSTEXIST | FOS_FORCEFILESYSTEM)
                .map_err(err)?;
            match dialog.Show(Some(GetForegroundWindow())) {
                Err(error) if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => {
                    return Ok(None);
                }
                result => result.map_err(err)?,
            }
            let path = dialog
                .GetResult()
                .map_err(err)?
                .GetDisplayName(SIGDN_FILESYSPATH)
                .map_err(err)?;
            let result = PathBuf::from(std::ffi::OsString::from_wide(path.as_wide()));
            CoTaskMemFree(Some(path.0.cast()));
            Ok(Some(result))
        }
    }
}

fn set_transparent(hwnd: HWND, transparent: bool) -> Result<(), String> {
    let mut blur = DWM_BLURBEHIND {
        dwFlags: DWM_BB_ENABLE,
        fEnable: transparent.into(),
        ..Default::default()
    };
    if transparent {
        // An empty blur region enables alpha composition without a blur effect,
        // matching Winit's initial transparent-window setup.
        let region = unsafe { CreateRectRgn(0, 0, -1, -1) };
        if region.is_invalid() {
            return Err("CreateRectRgn for transparent window failed".into());
        }
        blur.hRgnBlur = region;
        blur.dwFlags |= DWM_BB_BLURREGION;
    }
    let result = unsafe { DwmEnableBlurBehindWindow(hwnd, &blur) }.map_err(err);
    if transparent {
        let _ = unsafe { DeleteObject(blur.hRgnBlur.into()) };
    }
    result
}
impl Drop for Platform {
    fn drop(&mut self) {
        for &(native, quick) in self.windows.get_mut().values() {
            if !quick {
                self.menu.detach(HWND(native as _));
            }
        }
    }
}

fn hwnd(window: &Window) -> Result<HWND, String> {
    match window.window_handle().map_err(err)?.as_raw() {
        RawWindowHandle::Win32(handle) => Ok(HWND(handle.hwnd.get() as _)),
        _ => Err("expected a Windows HWND".into()),
    }
}
fn wide(value: &OsStr) -> Vec<u16> {
    value.encode_wide().chain(Some(0)).collect()
}
fn err(error: impl std::fmt::Display) -> String {
    error.to_string()
}
fn link_target(target: &str, cwd: &Path) -> Result<OsString, String> {
    if target.is_empty() || target.chars().any(char::is_control) {
        return Err("URL or file path is empty or contains control characters".into());
    }
    let path = Path::new(target);
    let valid_scheme = target.split_once(':').is_some_and(|(scheme, _)| {
        !scheme.is_empty()
            && scheme.bytes().enumerate().all(|(i, b)| {
                b.is_ascii_alphabetic() || (i != 0 && (b.is_ascii_digit() || b"+-.".contains(&b)))
            })
    });
    if path.is_absolute() || valid_scheme {
        return Ok(target.into());
    }
    if let Some(relative) = target
        .strip_prefix("~/")
        .or_else(|| target.strip_prefix("~\\"))
    {
        return Ok(rustty::app_paths::home_dir()
            .map_err(err)?
            .join(relative)
            .into_os_string());
    }
    Ok(cwd.join(path).into_os_string())
}

fn shell_open(value: &OsStr, verb: PCWSTR) -> Result<(), String> {
    let value = wide(value);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as _,
        fMask: SEE_MASK_FLAG_NO_UI,
        lpVerb: verb,
        lpFile: PCWSTR(value.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(err)
}

#[cfg(test)]
mod link_tests {
    use super::*;

    #[test]
    fn links_keep_urls_and_resolve_paths_against_the_pane_directory() {
        let cwd = Path::new(r"C:\work");
        for target in [
            "https://example.org",
            "file:///C:/work/file.rs",
            r"D:\file.rs",
        ] {
            assert_eq!(link_target(target, cwd).unwrap(), OsString::from(target));
        }
        assert_eq!(
            link_target("src/file.rs", cwd).unwrap(),
            cwd.join("src/file.rs")
        );
        assert_eq!(
            link_target("~/file.rs", cwd).unwrap(),
            rustty::app_paths::home_dir().unwrap().join("file.rs")
        );
        for target in ["", "file\nname", "https://example.org/\0"] {
            assert!(link_target(target, cwd).is_err());
        }
    }
}
