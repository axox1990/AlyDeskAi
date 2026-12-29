//! Physical-pixel Win32 desktop. No window handles cross thread boundaries.

pub(crate) mod gdi;
mod input;

use std::{
    io,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW},
        System::Threading::{AttachThreadInput, GetCurrentThreadId},
        UI::{
            HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
            Input::KeyboardAndMouse::{GetAsyncKeyState, SetActiveWindow, VK_LBUTTON, VK_RBUTTON},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

use super::*;
use gdi::{Dib, PhysicalPixels};
pub(crate) use input::is_own_input;

pub(crate) const PILL_PROPERTY: PCWSTR = w!("DeskDive.Pill");
// Back-to-back VK_PACKET bursts drop or repeat characters in Win11 Notepad; 5 ms still fails, 10 ms holds, 15 ms adds margin.
const TEXT_CHAR_GAP: std::time::Duration = std::time::Duration::from_millis(15);

#[derive(Clone)]
pub struct Win32Desktop {
    core: Arc<DesktopCore>,
}

fn backend(error: io::Error) -> DesktopError {
    DesktopError::Backend(error.to_string())
}

impl Win32Desktop {
    pub fn new() -> Result<Self, DesktopError> {
        let desktop = Self {
            core: Arc::default(),
        };
        desktop.monitors()?;
        // Probe the actual input desktop. A service may have display metrics
        // but no permission to read pixels from the interactive session.
        Dib::capture(Rect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        })
        .map_err(|error| DesktopError::Unavailable(error.to_string()))?;
        Ok(desktop)
    }
}

fn rect(raw: RECT) -> Rect {
    Rect {
        x: raw.left,
        y: raw.top,
        width: raw.right.abs_diff(raw.left),
        height: raw.bottom.abs_diff(raw.top),
    }
}

unsafe extern "system" fn collect_monitor(
    monitor: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> i32 {
    // EnumDisplayMonitors invokes the callback synchronously.
    unsafe { &mut *(data as *mut Vec<HMONITOR>) }.push(monitor);
    1
}

fn monitor_info(monitor: HMONITOR) -> Result<MonitorInfo, DesktopError> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) } == 0 {
        return Err(backend(io::Error::last_os_error()));
    }
    let (mut dpi, mut vertical) = (0, 0);
    let result = unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut vertical) };
    if result < 0 || dpi == 0 {
        return Err(DesktopError::Backend(format!(
            "GetDpiForMonitor: {result:#x}"
        )));
    }
    let device = info
        .szDevice
        .split(|&ch| ch == 0)
        .next()
        .unwrap_or_default();
    Ok(MonitorInfo {
        id: String::from_utf16_lossy(device),
        bounds: rect(info.monitorInfo.rcMonitor),
        scale_factor: f64::from(dpi) / 96.0,
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
    })
}

pub(crate) fn exclude_from_capture(hwnd: HWND) -> bool {
    let mut actual = WDA_NONE;
    unsafe {
        SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) != 0
            && GetWindowDisplayAffinity(hwnd, &mut actual) != 0
            && actual == WDA_EXCLUDEFROMCAPTURE
    }
}

fn probe_exclusion() -> bool {
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
            w!("STATIC"),
            null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        );
        if hwnd.is_null() {
            return false;
        }
        let excluded = exclude_from_capture(hwnd);
        DestroyWindow(hwnd);
        excluded
    }
}

fn window_text(hwnd: HWND) -> (String, String) {
    unsafe {
        let mut title = vec![0; GetWindowTextLengthW(hwnd) as usize + 1];
        let length = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
        let mut class = [0; 256];
        let class_len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
        (
            String::from_utf16_lossy(&title[..length.max(0) as usize]),
            String::from_utf16_lossy(&class[..class_len.max(0) as usize]),
        )
    }
}

unsafe extern "system" fn collect_window(hwnd: HWND, data: LPARAM) -> i32 {
    unsafe { &mut *(data as *mut Vec<HWND>) }.push(hwnd);
    1
}

/// Find an already-open spreadsheet window (Excel class XLMAIN, or a
/// title naming Excel/a workbook) and bring it to the foreground.
/// Aly 2026-12-20: "استخدم نافذة اكسل المفتوحة" was rejected because
/// the bubble panel held focus; the app must activate Excel itself.
fn activate_spreadsheet_window() -> bool {
    activate_window_matching(|title, class| {
        class.eq_ignore_ascii_case("XLMAIN")
            || title.contains("excel")
            || ["إكسل", "اكسل", "مصنف"]
                .iter()
                .any(|name| title.contains(name))
            || [".xlsx", ".xlsm", ".xls", ".ods", ".csv"]
                .iter()
                .any(|ext| title.contains(ext))
    })
}

/// Bring an already-open browser window forward (Aly 2026-12-21:
/// "افتح يوتيوب في التاب الخالي" opened Edge because the URL went to
/// the default browser instead of the Brave window in front of him).
fn activate_browser_window(name: Option<&str>) -> bool {
    let want = name.map(|n| n.to_ascii_lowercase());
    activate_window_matching(|title, _class| {
        let browsers = [
            ("brave", "brave"),
            ("chrome", "google chrome"),
            ("edge", "microsoft edge"),
            ("firefox", "firefox"),
            ("opera", "opera"),
            ("vivaldi", "vivaldi"),
        ];
        browsers.iter().any(|(key, suffix)| {
            want.as_deref().is_none_or(|w| w.contains(key))
                && (title == *suffix
                    || title.ends_with(&format!(" - {suffix}"))
                    || title.ends_with(&format!(" \u{2014} {suffix}")))
        })
    })
}

fn activate_window_matching(matches: impl Fn(&str, &str) -> bool) -> bool {
    unsafe {
        let mut windows: Vec<HWND> = Vec::new();
        EnumWindows(Some(collect_window), (&raw mut windows) as LPARAM);
        let own_pid = std::process::id();
        let target = windows.into_iter().find(|&hwnd| {
            if IsWindowVisible(hwnd) == 0 {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == own_pid {
                return false;
            }
            let (title, class) = window_text(hwnd);
            matches(&title.to_ascii_lowercase(), &class)
        });
        let Some(hwnd) = target else { return false };
        if IsIconic(hwnd) != 0 {
            ShowWindow(hwnd, SW_RESTORE);
        }
        // Foreground lock: attach to the current foreground thread's
        // input queue so SetForegroundWindow is honored.
        let foreground = GetForegroundWindow();
        let fg_thread = if foreground.is_null() {
            0
        } else {
            GetWindowThreadProcessId(foreground, null_mut())
        };
        let own_thread = GetCurrentThreadId();
        let attached = fg_thread != 0
            && fg_thread != own_thread
            && AttachThreadInput(own_thread, fg_thread, 1) != 0;
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        SetActiveWindow(hwnd);
        if attached {
            AttachThreadInput(own_thread, fg_thread, 0);
        }
        // Verify, with a short settle for the shell.
        for _ in 0..10 {
            if GetForegroundWindow() == hwnd {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            SetForegroundWindow(hwnd);
        }
        GetForegroundWindow() == hwnd
    }
}

impl Driver for Win32Desktop {
    fn core(&self) -> &DesktopCore {
        &self.core
    }

    fn monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError> {
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        let mut handles: Vec<HMONITOR> = Vec::new();
        let ok = unsafe {
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(collect_monitor),
                (&raw mut handles) as LPARAM,
            )
        };
        if ok == 0 || handles.is_empty() {
            return Err(DesktopError::Unavailable(format!(
                "EnumDisplayMonitors: {}",
                io::Error::last_os_error()
            )));
        }
        let mut monitors = handles
            .into_iter()
            .map(monitor_info)
            .collect::<Result<Vec<_>, _>>()?;
        // A change in enumeration order alone does not invalidate a frame.
        monitors.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(monitors)
    }

    fn capture(&self, bounds: Rect) -> Result<RgbaImage, DesktopError> {
        Dib::capture(bounds).map_err(backend)
    }

    fn active_window(&self) -> Result<Option<WindowInfo>, DesktopError> {
        let _pixels = PhysicalPixels::enter().map_err(backend)?;
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return Ok(None);
            }
            let mut title = vec![0; GetWindowTextLengthW(hwnd) as usize + 1];
            let length = GetWindowTextW(hwnd, title.as_mut_ptr(), title.len() as i32);
            let mut class = [0; 256];
            let class_len = GetClassNameW(hwnd, class.as_mut_ptr(), class.len() as i32);
            let mut bounds = RECT::default();
            Ok(Some(WindowInfo {
                id: format!("{hwnd:p}"),
                title: String::from_utf16_lossy(&title[..length as usize]),
                app: (class_len > 0)
                    .then(|| String::from_utf16_lossy(&class[..class_len as usize])),
                bounds: (GetWindowRect(hwnd, &mut bounds) != 0).then(|| rect(bounds)),
            }))
        }
    }

    fn activate_spreadsheet(&self) -> bool {
        activate_spreadsheet_window()
    }
    fn activate_browser(&self, name: Option<&str>) -> bool {
        activate_browser_window(name)
    }

    fn pointer(&self) -> Result<Option<(i32, i32, bool, bool)>, DesktopError> {
        let mut point = POINT::default();
        unsafe {
            if GetPhysicalCursorPos(&mut point) == 0 {
                return Err(backend(io::Error::last_os_error()));
            }
            Ok(Some((
                point.x,
                point.y,
                GetAsyncKeyState(VK_LBUTTON.into()) < 0,
                GetAsyncKeyState(VK_RBUTTON.into()) < 0,
            )))
        }
    }

    fn move_to(&self, x: i32, y: i32) -> Result<(), DesktopError> {
        input::move_to(x, y)
    }

    fn button(&self, button: MouseButton, pressed: bool) -> Result<(), DesktopError> {
        input::button(button, pressed)
    }

    fn wheel(&self, delta: i32) -> Result<(), DesktopError> {
        input::wheel(delta)
    }

    fn key(&self, key: &str, pressed: bool) -> Result<(), DesktopError> {
        input::key(key, pressed)
    }

    async fn type_text(&self, text: &str) -> Result<(), DesktopError> {
        // Adaptive pacing: Win11 Notepad drops/repeats characters from
        // VK_PACKET bursts, so it keeps the proven per-character gap.
        // Everywhere else, batch 8 characters per SendInput with a
        // short gap between batches — roughly 4x faster typing that
        // still reads as a fast human typist, not a paste.
        let notepad = self
            .active_window()
            .ok()
            .flatten()
            .and_then(|window| window.app)
            .is_some_and(|class| class.eq_ignore_ascii_case("Notepad"));
        if notepad {
            for (index, ch) in text.chars().enumerate() {
                if index > 0 {
                    tokio::time::sleep(TEXT_CHAR_GAP).await;
                }
                input::type_char(ch)?;
            }
            return Ok(());
        }
        let chars: Vec<char> = text.chars().collect();
        for (index, batch) in chars.chunks(8).enumerate() {
            if index > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            input::type_batch(&batch.iter().collect::<String>())?;
        }
        Ok(())
    }

    fn input_events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        input::events()
    }

    fn caps(&self) -> Capabilities {
        Capabilities {
            capture: true,
            capture_exclusion: probe_exclusion(),
            input_injection: true,
            physical_input_monitoring: input::Hooks::install().is_ok(),
        }
    }
}
