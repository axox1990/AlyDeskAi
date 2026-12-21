//! Win32 implementation of the floating bubble/panel.
//!
//! Threading: [`run`] is async and owns the [`ControlHandle`]. All windows
//! live on one dedicated thread running the message pump. GUI → async goes
//! through a tokio unbounded channel (`send` never blocks the pump);
//! async → GUI goes through a std channel plus `PostMessageW(WM_APP + 1)`
//! to wake the pump, which drains updates inside the window procedure.
//! The only thing that crosses threads is the top-level `HWND` value (as
//! `isize`) for that `PostMessageW`.
//!
//! The top-level window and every child carry the `DeskDive.Pill` window
//! property, so the desktop input hook treats clicks on the panel as
//! on-overlay, and the top level is excluded
//! from capture so the panel never appears in screenshots sent to the
//! model.

use std::{
    cell::Cell,
    io,
    ptr::{null, null_mut},
    sync::mpsc as std_mpsc,
    time::{Duration, Instant},
};

use tokio::sync::{broadcast, mpsc, oneshot};
use windows_sys::{
    Win32::{
        Foundation::{
            COLORREF, ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT,
            POINT, RECT, WPARAM,
        },
        Graphics::Gdi::{
            BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, CLEARTYPE_QUALITY,
            CLIP_DEFAULT_PRECIS, CreateEllipticRgn, CreateFontW, CreatePen, CreateRoundRectRgn,
            CreateSolidBrush, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS, DT_CENTER,
            DT_NOPREFIX, DT_RTLREADING, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawFocusRect,
            DrawTextW, Ellipse, EndPaint, FF_DONTCARE, FillRect, GetMonitorInfoW, GetStockObject,
            HALFTONE, HBRUSH, HDC, HFONT, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
            MonitorFromPoint, NULL_BRUSH, NULL_PEN, OUT_DEFAULT_PRECIS, PAINTSTRUCT, PS_SOLID,
            RGBQUAD, RoundRect, SRCCOPY, SelectObject, SetBkColor, SetBkMode, SetStretchBltMode,
            SetTextColor, SetWindowRgn, StretchDIBits, TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::{
                DRAWITEMSTRUCT, EM_REPLACESEL, EM_SCROLLCARET, EM_SETCUEBANNER, EM_SETSEL,
                ODS_DISABLED, ODS_FOCUS, ODS_NOFOCUSRECT, ODS_SELECTED, WM_MOUSELEAVE,
            },
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{
                EnableWindow, ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT,
                TrackMouseEvent, VK_RETURN,
            },
            WindowsAndMessaging::{
                BN_CLICKED, BS_OWNERDRAW, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CallWindowProcW,
                CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, EN_CHANGE,
                ES_AUTOHSCROLL, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY, GWLP_USERDATA,
                GWLP_WNDPROC, GetClientRect, GetCursorPos, GetMessageW, GetParent,
                GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
                GetWindowTextW, HWND_TOPMOST, IDC_ARROW, KillTimer, LoadCursorW, MSG, MoveWindow,
                PostMessageW, PostQuitMessage, RegisterClassW, RemovePropW, SM_CXSCREEN,
                SM_CYSCREEN, SPI_GETWORKAREA, SW_HIDE, SW_SHOWNA, SW_SHOWNOACTIVATE,
                SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageW, SetForegroundWindow,
                SetPropW, SetTimer, SetWindowDisplayAffinity, SetWindowLongPtrW, SetWindowPos,
                SetWindowTextW, ShowWindow, SystemParametersInfoW, TranslateMessage,
                UnregisterClassW, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CAPTURECHANGED, WM_CHAR,
                WM_CLOSE, WM_COMMAND, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC, WM_DESTROY,
                WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DRAWITEM, WM_ERASEBKGND, WM_KEYDOWN,
                WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_NCCREATE, WM_NCDESTROY, WM_PAINT,
                WM_SETFONT, WM_TIMER, WNDCLASSW, WNDPROC, WS_CHILD, WS_CLIPCHILDREN,
                WS_EX_CLIENTEDGE, WS_EX_RIGHT, WS_EX_RTLREADING, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
                WS_POPUP, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
            },
        },
    },
    core::{PCWSTR, w},
};

use super::{
    GuiError, GuiOptions, MicAction, Panel, SubmitAction, Transcript, ends_reply, mic_action,
    resume_enabled, status_rgb, submit_action, title_line, welcome_text,
};
use crate::control::{ControlHandle, SessionEvent, SessionState};

const CLASS: PCWSTR = w!("AlyDeskAi.Gui");
/// Same property the HUD pill carries; the input hook checks it (walking
/// up parents) to tell panel clicks apart.
const PILL_PROPERTY: PCWSTR = w!("DeskDive.Pill");
const WM_APP_UPDATE: u32 = WM_APP + 1;
const TIMER_TICK: usize = 1;
const TICK_MS: u32 = 250;
/// Mouse must stay outside this long before the panel collapses.
const COLLAPSE_GRACE: Duration = Duration::from_millis(800);
/// Pointer travel (physical px) that turns a click into a drag.
const DRAG_THRESHOLD: i32 = 5;

// Logical (96 dpi) sizes; scaled by the window DPI at runtime.
const BUBBLE: i32 = 64;
const PANEL_W: i32 = 430;
const PANEL_H: i32 = 540;
const PAD: i32 = 12;
const TITLE_H: i32 = 46;

const IDC_SEND: usize = 101;
const IDC_MIC: usize = 102;
const IDC_STOP: usize = 103;
const IDC_RESUME: usize = 104;
const IDC_CLOSE: usize = 105;
const IDC_PIN: usize = 106;
const IDC_CONFIRM: usize = 107;
const IDC_CANCEL: usize = 108;
const IDC_INPUT: usize = 109;
const IDC_TRANSCRIPT: usize = 110;
const IDC_SETTINGS: usize = 111;

/// GUI thread → async task.
enum GuiAction {
    Submit(String),
    Stop,
    Resume,
    MicToggle,
    Confirm(u64),
    Cancel(u64),
    Quit,
}

/// Async task → GUI thread.
enum GuiUpdate {
    State(SessionState),
    ReplyDelta(String),
    UserDelta(String),
    Note(String),
    ErrorNote(String),
    Review { review_id: u64, summary: String },
    MicLevel(u8),
    Partial(String),
}

pub(super) async fn run(control: ControlHandle, options: GuiOptions) -> Result<(), GuiError> {
    let mut events = control
        .events()
        .await
        .map_err(|e| GuiError(format!("Could not subscribe to session events: {e}")))?;
    let mut state = control
        .status()
        .await
        .map(|status| status.state)
        .unwrap_or(SessionState::Ready);
    let voice_available = options.voice_note.is_none();

    let (actions_tx, mut actions_rx) = mpsc::unbounded_channel::<GuiAction>();
    let (updates_tx, updates_rx) = std_mpsc::channel::<GuiUpdate>();
    let (ready_tx, ready_rx) = oneshot::channel::<Result<isize, String>>();
    std::thread::Builder::new()
        .name("alydeskai-gui".to_string())
        .spawn(move || {
            gui_thread(
                updates_rx,
                actions_tx,
                options.voice_note,
                options.provider_note,
                ready_tx,
            )
        })
        .map_err(|e| GuiError(format!("Could not start the GUI thread: {e}")))?;
    let hwnd = ready_rx
        .await
        .map_err(|_| GuiError("GUI thread exited before creating its window".to_string()))?
        .map_err(GuiError)?;

    // Unbounded std channel + wake message: sending never blocks, and a
    // failed PostMessage just means the window is already gone (the action
    // channel closing ends this loop). Arc so spawned action tasks can
    // report back without blocking event forwarding.
    let send_update: std::sync::Arc<dyn Fn(GuiUpdate) + Send + Sync> =
        std::sync::Arc::new(move |update: GuiUpdate| {
            let _ = updates_tx.send(update);
            unsafe {
                PostMessageW(hwnd as HWND, WM_APP_UPDATE, 0, 0);
            }
        });
    send_update(GuiUpdate::State(state));

    // Actions run in spawned tasks, serialized through one gate so their
    // order is preserved, while this loop keeps forwarding session events
    // (ack notes, replies, errors) even if an action await hangs. Awaiting
    // submit/confirm inline here used to freeze the panel with zero
    // reaction for the whole command.
    let action_gate = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let mut events_open = true;
    loop {
        tokio::select! {
            action = actions_rx.recv() => {
                match action {
                    None => {
                        return Err(GuiError(
                            "GUI thread exited unexpectedly".to_string(),
                        ));
                    }
                    Some(GuiAction::Quit) => {
                        crate::diag::log("gui_quit_received");
                        return Ok(());
                    }
                    Some(action) => {
                        // Event only, never the command text.
                        match action {
                            GuiAction::Submit(_) => {
                                crate::diag::log("gui_submit_received")
                            }
                            GuiAction::Stop => crate::diag::log("gui_stop_received"),
                            GuiAction::Resume => {
                                crate::diag::log("gui_resume_received")
                            }
                            _ => {}
                        }
                        let control = control.clone();
                        let send_update = send_update.clone();
                        let action_gate = action_gate.clone();
                        let state = state;
                        tokio::spawn(async move {
                            let _guard = action_gate.lock().await;
                            run_action(&control, state, voice_available, action, &*send_update)
                                .await;
                        });
                    }
                }
            }
            event = events.recv(), if events_open => {
                match event {
                    Ok(SessionEvent::State(next)) => {
                        state = next;
                        send_update(GuiUpdate::State(next));
                    }
                    Ok(SessionEvent::Text(delta)) => {
                        send_update(GuiUpdate::ReplyDelta(delta));
                    }
                    Ok(SessionEvent::UserText(delta)) => {
                        send_update(GuiUpdate::UserDelta(delta));
                    }
                    Ok(SessionEvent::Note(note)) => {
                        send_update(GuiUpdate::Note(note));
                    }
                    Ok(SessionEvent::Error(error)) => {
                        send_update(GuiUpdate::ErrorNote(crate::diag::arabic_error(&error)));
                    }
                    Ok(SessionEvent::Review { review_id, summary }) => {
                        state = SessionState::Reviewing;
                        send_update(GuiUpdate::Review { review_id, summary });
                    }
                    Ok(SessionEvent::MicLevel(level)) => {
                        send_update(GuiUpdate::MicLevel(level));
                    }
                    Ok(SessionEvent::Partial(text)) => {
                        send_update(GuiUpdate::Partial(text));
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        send_update(GuiUpdate::ErrorNote(
                            "فاتتني شوية تحديثات من الجلسة، بحدّث الحالة دلوقتي.".to_string(),
                        ));
                        if let Ok(status) = control.status().await {
                            state = status.state;
                            send_update(GuiUpdate::State(state));
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => {
                        events_open = false;
                        state = SessionState::Terminated;
                        send_update(GuiUpdate::State(SessionState::Terminated));
                    }
                }
            }
        }
    }
}

/// One GUI action against the control handle. Runs in a spawned task (see
/// the gate in `run`), never inline in the event-forwarding loop.
async fn run_action(
    control: &ControlHandle,
    state: SessionState,
    voice_available: bool,
    action: GuiAction,
    send_update: &(dyn Fn(GuiUpdate) + Send + Sync),
) {
    match action {
        GuiAction::Submit(text) => submit(control, state, text, send_update).await,
        GuiAction::Stop => {
            if let Err(e) = control.pause().await {
                send_update(GuiUpdate::ErrorNote(format!("الإيقاف فشل: {e}")));
            }
        }
        GuiAction::Resume => {
            if let Err(e) = control.resume().await {
                send_update(GuiUpdate::ErrorNote(format!("الاستئناف فشل: {e}")));
            }
        }
        GuiAction::MicToggle => {
            let action = mic_action(state, voice_available);
            match action {
                MicAction::Pause => send_update(GuiUpdate::Note(
                    "🎙 وقفت السمع. دوس 🎙 تاني عشان أشغّله.".into(),
                )),
                MicAction::Resume => send_update(GuiUpdate::Note(
                    "🎙 بشغّل الميكروفون… اتكلم وهتشوف مستوى صوتك على الزرار.".into(),
                )),
                MicAction::None => {}
            }
            let result = match action {
                MicAction::Pause => Some(control.set_mic(false).await),
                MicAction::Resume => Some(control.set_mic(true).await),
                MicAction::None => None,
            };
            if let Some(Err(e)) = result {
                send_update(GuiUpdate::ErrorNote(format!("الصوت: {e}")));
            }
        }
        GuiAction::Confirm(review_id) => {
            if let Err(e) = control.confirm_review(review_id).await {
                send_update(GuiUpdate::ErrorNote(format!("التأكيد فشل: {e}")));
            }
        }
        GuiAction::Cancel(review_id) => {
            if let Err(e) = control.cancel_review(review_id).await {
                send_update(GuiUpdate::ErrorNote(format!("الإلغاء فشل: {e}")));
            }
        }
        GuiAction::Quit => {}
    }
}

/// Typed submit, decided against the async side's authoritative state
/// (the GUI already appended the user line for the common case; a race
/// that lands in Reviewing/Terminated is explained with a note instead).
async fn submit(
    control: &ControlHandle,
    state: SessionState,
    text: String,
    send_update: &(dyn Fn(GuiUpdate) + Send + Sync),
) {
    match submit_action(state, &text) {
        SubmitAction::Empty => {}
        SubmitAction::BlockedReviewing => send_update(GuiUpdate::Note(
            "الأمر متبعتش: فيه خطوة مستنية تأكيدك فوق الأول.".to_string(),
        )),
        SubmitAction::BlockedTerminated => send_update(GuiUpdate::Note(
            "الأمر متبعتش: الجلسة انتهت، شغّل AlyDeskAi من جديد.".to_string(),
        )),
        SubmitAction::Send { resume_first } => {
            if resume_first && let Err(e) = control.resume().await {
                send_update(GuiUpdate::ErrorNote(format!(
                    "مقدرتش أكمل من الوقفة، الأمر متبعتش: {e}"
                )));
                return;
            }
            if let Err(e) = control.command(text).await {
                send_update(GuiUpdate::ErrorNote(format!("الأمر متبعتش: {e}")));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// GUI thread
// ---------------------------------------------------------------------------

fn gui_thread(
    updates: std_mpsc::Receiver<GuiUpdate>,
    actions: mpsc::UnboundedSender<GuiAction>,
    voice_note: Option<String>,
    provider_note: Option<String>,
    ready: oneshot::Sender<Result<isize, String>>,
) {
    // Physical pixels on this thread only; restored before it exits so no
    // other code inherits the awareness context.
    let previous_dpi =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    match create_window(updates, actions, voice_note, provider_note) {
        Ok(hwnd) => {
            let _ = ready.send(Ok(hwnd as isize));
            pump();
            // The window is destroyed by the close path; unregistering is
            // best-effort (it fails harmlessly if a window still exists).
            unsafe {
                UnregisterClassW(CLASS, GetModuleHandleW(null()));
            }
        }
        Err(error) => {
            let _ = ready.send(Err(error));
        }
    }
    if !previous_dpi.is_null() {
        unsafe {
            SetThreadDpiAwarenessContext(previous_dpi);
        }
    }
}

fn pump() {
    let mut msg = MSG::default();
    loop {
        // GetMessageW returns 0 on WM_QUIT and -1 on error.
        let result = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
        if result <= 0 {
            break;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct Drag {
    start_cursor: POINT,
    start_origin: POINT,
    moved: bool,
}

/// Everything the window procedure needs. Boxed and owned by the top-level
/// window via `GWLP_USERDATA`; freed in `WM_NCDESTROY`. Only ever touched
/// on the GUI thread.
struct GuiState {
    hwnd: HWND,
    title: HWND,
    note: HWND,
    review_label: HWND,
    transcript_edit: HWND,
    input: HWND,
    send_btn: HWND,
    mic_btn: HWND,
    stop_btn: HWND,
    resume_btn: HWND,
    close_btn: HWND,
    pin_btn: HWND,
    confirm_btn: HWND,
    cancel_btn: HWND,
    settings_btn: HWND,
    actions: mpsc::UnboundedSender<GuiAction>,
    updates: std_mpsc::Receiver<GuiUpdate>,
    panel: Panel,
    state: SessionState,
    voice_note: Option<String>,
    mic_level: u8,
    hearing: String,
    transcript: Transcript,
    review_id: Option<u64>,
    review_answered: bool,
    terminated_noted: bool,
    /// Owner already sent an Arabic ⏸/⛔ note for this pause/termination;
    /// don't add a second generic one on the State event.
    pause_note_seen: bool,
    /// Bottom-right corner the bubble/panel grows from.
    anchor: POINT,
    scale: f32,
    outside_since: Option<Instant>,
    drag: Option<Drag>,
    font: HFONT,
    font_bold: HFONT,
    font_title: HFONT,
    font_bubble: HFONT,
    brush_bg: HBRUSH,
    brush_surface: HBRUSH,
    brush_review: HBRUSH,
}

impl GuiState {
    fn voice_available(&self) -> bool {
        self.voice_note.is_none()
    }

    fn px(&self, logical: i32) -> i32 {
        (logical as f32 * self.scale).round() as i32
    }

    fn children(&self) -> [HWND; 14] {
        [
            self.title,
            self.note,
            self.review_label,
            self.transcript_edit,
            self.input,
            self.send_btn,
            self.mic_btn,
            self.stop_btn,
            self.resume_btn,
            self.close_btn,
            self.pin_btn,
            self.confirm_btn,
            self.cancel_btn,
            self.settings_btn,
        ]
    }

    /// Delete owned GDI objects. Called once from `WM_NCDESTROY`, after
    /// the children (the only font users) are already destroyed.
    fn cleanup_gdi(&mut self) {
        unsafe {
            for font in [self.font, self.font_bold, self.font_title, self.font_bubble] {
                if !font.is_null() {
                    DeleteObject(font);
                }
            }
            for brush in [self.brush_bg, self.brush_surface, self.brush_review] {
                if !brush.is_null() {
                    DeleteObject(brush);
                }
            }
        }
        self.font = null_mut();
        self.font_bold = null_mut();
        self.font_title = null_mut();
        self.font_bubble = null_mut();
        self.brush_bg = null_mut();
        self.brush_surface = null_mut();
        self.brush_review = null_mut();
    }
}

fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

const COL_BG: (u8, u8, u8) = (28, 31, 40);
const COL_SURFACE: (u8, u8, u8) = (38, 42, 54);
const COL_REVIEW_BG: (u8, u8, u8) = (66, 48, 20);
const COL_TEXT: (u8, u8, u8) = (235, 238, 245);
const COL_MUTED: (u8, u8, u8) = (160, 168, 185);
const COL_AMBER: (u8, u8, u8) = (255, 196, 86);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn set_text(hwnd: HWND, text: &str) {
    // Win32 multiline EDIT wants CRLF; bare LF clips/glues lines.
    let wide = wide(&text.replace('\n', "\r\n"));
    unsafe {
        SetWindowTextW(hwnd, wide.as_ptr());
    }
}

fn get_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let copied = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..copied.max(0) as usize])
    }
}

fn last_error(what: &str) -> String {
    format!("{what}: {}", io::Error::last_os_error())
}

/// Primary monitor work area (excludes the taskbar), in physical pixels.
fn primary_work_area() -> RECT {
    let mut rect = RECT::default();
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            (&raw mut rect).cast(),
            Default::default(),
        )
    };
    if ok != 0 && rect.right > rect.left && rect.bottom > rect.top {
        return rect;
    }
    RECT {
        left: 0,
        top: 0,
        right: unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(BUBBLE),
        bottom: unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(BUBBLE),
    }
}

/// Work area of the monitor nearest `point`, for clamping after a drag.
fn work_area_at(point: POINT) -> RECT {
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    if !monitor.is_null() {
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(monitor, &mut info) } != 0 {
            return info.rcWork;
        }
    }
    primary_work_area()
}

fn create_child(
    parent: HWND,
    class: PCWSTR,
    text: PCWSTR,
    style: u32,
    ex_style: u32,
    id: usize,
) -> Result<HWND, String> {
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class,
            text,
            style,
            0,
            0,
            10,
            10,
            parent,
            id as _,
            GetModuleHandleW(null()),
            null(),
        )
    };
    if hwnd.is_null() {
        return Err(last_error("CreateWindowExW (child)"));
    }
    // Safety for the input hook even if it does not walk up parents.
    if unsafe { SetPropW(hwnd, PILL_PROPERTY, hwnd as HANDLE) } == 0 {
        tracing::warn!("SetPropW failed for a GUI child window");
    }
    Ok(hwnd)
}

fn make_font(scale: f32, points: f32, weight: i32) -> HFONT {
    // Negative height = character height in pixels for the point size.
    let height = -((points * scale * 96.0 / 72.0).round() as i32);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            u32::from(DEFAULT_CHARSET),
            u32::from(OUT_DEFAULT_PRECIS),
            u32::from(CLIP_DEFAULT_PRECIS),
            u32::from(CLEARTYPE_QUALITY),
            u32::from(DEFAULT_PITCH | FF_DONTCARE),
            w!("Segoe UI"),
        )
    }
}

/// (Re)create the fonts for the current scale and push them to children.
/// Old fonts are deleted only after children reference the new ones.
fn refresh_fonts(state: &mut GuiState) {
    let old = [
        state.font,
        state.font_bold,
        state.font_title,
        state.font_bubble,
    ];
    state.font = make_font(state.scale, 11.0, 400);
    state.font_bold = make_font(state.scale, 11.0, 600);
    state.font_title = make_font(state.scale, 13.0, 600);
    state.font_bubble = make_font(state.scale, 15.0, 700);
    unsafe {
        for (hwnd, font) in [
            (state.title, state.font_title),
            (state.note, state.font),
            (state.review_label, state.font),
            (state.transcript_edit, state.font),
            (state.input, state.font),
            (state.send_btn, state.font_bold),
            (state.mic_btn, state.font_bold),
            (state.stop_btn, state.font_bold),
            (state.resume_btn, state.font_bold),
            (state.close_btn, state.font_bold),
            (state.pin_btn, state.font_bold),
            (state.confirm_btn, state.font_bold),
            (state.cancel_btn, state.font_bold),
            (state.settings_btn, state.font_bold),
        ] {
            if !hwnd.is_null() && !font.is_null() {
                SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1);
            }
        }
        for font in old {
            if !font.is_null() {
                DeleteObject(font);
            }
        }
    }
}

fn create_window(
    updates: std_mpsc::Receiver<GuiUpdate>,
    actions: mpsc::UnboundedSender<GuiAction>,
    voice_note: Option<String>,
    provider_note: Option<String>,
) -> Result<HWND, String> {
    let instance = unsafe { GetModuleHandleW(null()) };
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        // No class background: WM_PAINT fills everything (bubble circle
        // and panel), WM_ERASEBKGND is suppressed.
        hbrBackground: null_mut(),
        lpszClassName: CLASS,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0
        && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
    {
        return Err(last_error("RegisterClassW"));
    }

    let work = primary_work_area();
    let margin = 16;
    let anchor = POINT {
        x: work.right - margin,
        y: work.bottom - margin,
    };
    let welcome = welcome_text(voice_note.as_deref(), provider_note.as_deref());
    let state = Box::new(GuiState {
        hwnd: null_mut(),
        title: null_mut(),
        note: null_mut(),
        review_label: null_mut(),
        transcript_edit: null_mut(),
        input: null_mut(),
        send_btn: null_mut(),
        mic_btn: null_mut(),
        stop_btn: null_mut(),
        resume_btn: null_mut(),
        close_btn: null_mut(),
        pin_btn: null_mut(),
        confirm_btn: null_mut(),
        cancel_btn: null_mut(),
        settings_btn: null_mut(),
        actions,
        updates,
        panel: Panel::new(),
        state: SessionState::Ready,
        voice_note,
        mic_level: 0,
        hearing: String::new(),
        transcript: Transcript::new(welcome.clone()),
        review_id: None,
        review_answered: false,
        terminated_noted: false,
        pause_note_seen: false,
        anchor,
        scale: 1.0,
        outside_since: None,
        drag: None,
        font: null_mut(),
        font_bold: null_mut(),
        font_title: null_mut(),
        font_bubble: null_mut(),
        brush_bg: unsafe { CreateSolidBrush(rgb(COL_BG.0, COL_BG.1, COL_BG.2)) },
        brush_surface: unsafe {
            CreateSolidBrush(rgb(COL_SURFACE.0, COL_SURFACE.1, COL_SURFACE.2))
        },
        brush_review: unsafe {
            CreateSolidBrush(rgb(COL_REVIEW_BG.0, COL_REVIEW_BG.1, COL_REVIEW_BG.2))
        },
    });
    // Ownership passes to the window; WM_NCCREATE stores the pointer in
    // GWLP_USERDATA and WM_NCDESTROY frees it. If creation fails before
    // that, we reclaim the box below.
    let state_ptr = Box::into_raw(state);
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            w!("AlyDeskAi"),
            WS_POPUP | WS_CLIPCHILDREN,
            anchor.x - BUBBLE,
            anchor.y - BUBBLE,
            BUBBLE,
            BUBBLE,
            null_mut(),
            null_mut(),
            instance,
            state_ptr.cast(),
        )
    };
    if hwnd.is_null() {
        // The window never took ownership.
        drop(unsafe { Box::from_raw(state_ptr) });
        return Err(last_error("CreateWindowExW"));
    }
    // From here on, failures destroy the window (freeing the state via
    // WM_NCDESTROY) before returning the error.
    let build = |state: &mut GuiState| -> Result<(), String> {
        state.hwnd = hwnd;
        if unsafe { SetPropW(hwnd, PILL_PROPERTY, hwnd as HANDLE) } == 0 {
            return Err(last_error("SetPropW"));
        }
        if unsafe { SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE) } == 0 {
            // Not fatal, but the panel could leak into model screenshots.
            tracing::warn!("SetWindowDisplayAffinity failed; GUI may appear in captures");
        }
        let dpi = unsafe { GetDpiForWindow(hwnd) };
        if dpi > 0 {
            state.scale = (dpi as f32 / 96.0).clamp(0.75, 3.0);
        }

        let rtl = WS_EX_RTLREADING | WS_EX_RIGHT;
        // SS_LEFT (0) statics wrap text and, without SS_NOTIFY, let mouse
        // messages fall through to the parent (dragging by the title).
        state.title = create_child(hwnd, w!("STATIC"), null(), WS_CHILD, rtl, 0)?;
        if state.voice_note.is_some() {
            state.note = create_child(hwnd, w!("STATIC"), null(), WS_CHILD, rtl, 0)?;
        }
        // Readonly EDIT (not STATIC) so a long action summary scrolls
        // instead of clipping: Aly must be able to read exactly what he
        // is confirming.
        state.review_label = create_child(
            hwnd,
            w!("EDIT"),
            null(),
            WS_CHILD
                | WS_VSCROLL
                | (ES_MULTILINE as u32)
                | (ES_READONLY as u32)
                | (ES_AUTOVSCROLL as u32),
            rtl | WS_EX_CLIENTEDGE,
            0,
        )?;
        state.transcript_edit = create_child(
            hwnd,
            w!("EDIT"),
            null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | (ES_MULTILINE as u32)
                | (ES_READONLY as u32)
                | (ES_AUTOVSCROLL as u32),
            rtl | WS_EX_CLIENTEDGE,
            IDC_TRANSCRIPT,
        )?;
        state.input = create_child(
            hwnd,
            w!("EDIT"),
            null(),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (ES_AUTOHSCROLL as u32),
            rtl | WS_EX_CLIENTEDGE,
            IDC_INPUT,
        )?;
        let button = |text: PCWSTR, id: usize| {
            create_child(
                hwnd,
                w!("BUTTON"),
                text,
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | (BS_OWNERDRAW as u32),
                0,
                id,
            )
        };
        state.send_btn = button(w!("إرسال"), IDC_SEND)?;
        state.mic_btn = button(w!("🎙 صوت"), IDC_MIC)?;
        state.stop_btn = button(w!("⏹ إيقاف"), IDC_STOP)?;
        state.resume_btn = button(w!("▶ استئناف"), IDC_RESUME)?;
        state.close_btn = button(w!("✕"), IDC_CLOSE)?;
        state.pin_btn = button(w!("📌 ثبّت"), IDC_PIN)?;
        state.confirm_btn = button(w!("✅ تأكيد"), IDC_CONFIRM)?;
        state.cancel_btn = button(w!("❌ إلغاء"), IDC_CANCEL)?;
        state.settings_btn = button(w!("⚙ الإعدادات"), IDC_SETTINGS)?;

        refresh_fonts(state);
        if let Some(note) = &state.voice_note {
            set_text(state.note, &format!("🎙 {note}"));
        }
        set_text(state.transcript_edit, &welcome);
        let cue = wide("اكتب أمرك هنا… مثال: افتح الإكسل");
        unsafe {
            SendMessageW(state.input, EM_SETCUEBANNER, 1, cue.as_ptr() as LPARAM);
        }
        subclass_input(state.input);
        refresh_controls(state);
        apply_mode(state, false);
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        Ok(())
    };
    // SAFETY: state_ptr is the box WM_NCCREATE stored in GWLP_USERDATA;
    // this thread owns the window and no message is being dispatched.
    let state = unsafe { &mut *state_ptr };
    match build(state) {
        Ok(()) => Ok(hwnd),
        Err(error) => {
            unsafe {
                DestroyWindow(hwnd);
            }
            Err(error)
        }
    }
}

thread_local! {
    /// Original EDIT window procedure, restored implicitly by destruction.
    /// One GUI per process is expected; even with several, every input
    /// edit shares the same stock procedure.
    static INPUT_OLD_PROC: Cell<isize> = const { Cell::new(0) };
}

fn subclass_input(input: HWND) {
    let old = unsafe { SetWindowLongPtrW(input, GWLP_WNDPROC, input_proc as *const () as isize) };
    INPUT_OLD_PROC.with(|cell| cell.set(old));
}

/// Enter in the single-line input sends the command (and must not beep).
unsafe extern "system" fn input_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_KEYDOWN && wp == VK_RETURN as WPARAM {
        let parent = unsafe { GetParent(hwnd) };
        if !parent.is_null() {
            unsafe {
                PostMessageW(parent, WM_COMMAND, IDC_SEND as WPARAM, 0);
            }
        }
        return 0;
    }
    if msg == WM_CHAR && (wp == 13 || wp == 10) {
        return 0;
    }
    let old = INPUT_OLD_PROC.with(|cell| cell.get());
    if old == 0 {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: `old` is the procedure SetWindowLongPtrW returned for this
    // EDIT control, i.e. a valid WNDPROC.
    let proc: WNDPROC = unsafe { std::mem::transmute(old) };
    unsafe { CallWindowProcW(proc, hwnd, msg, wp, lp) }
}

/// Position children inside the expanded panel. All coordinates are
/// logical and scaled here; the transcript takes the leftover height.
fn layout(state: &GuiState) {
    let pad = state.px(PAD);
    let width = state.px(PANEL_W);
    let height = state.px(PANEL_H);
    let place = |hwnd: HWND, x: i32, y: i32, w: i32, h: i32| {
        if !hwnd.is_null() {
            unsafe {
                MoveWindow(hwnd, x, y, w.max(1), h.max(1), 1);
            }
        }
    };

    // Title row: close + pin on the left, title right-aligned (RTL).
    let title_y = state.px(10);
    let title_h = state.px(30);
    place(state.close_btn, pad, title_y, state.px(34), title_h);
    place(
        state.pin_btn,
        pad + state.px(40),
        title_y,
        state.px(84),
        title_h,
    );
    place(
        state.settings_btn,
        pad + state.px(132),
        title_y,
        state.px(96),
        title_h,
    );
    let title_x = pad + state.px(236);
    place(
        state.title,
        title_x,
        title_y,
        width - pad - title_x,
        title_h,
    );

    let mut y = title_y + title_h + state.px(4);
    if !state.note.is_null() {
        place(state.note, pad, y, width - 2 * pad, state.px(44));
        y += state.px(48);
    }
    if state.review_id.is_some() {
        place(state.review_label, pad, y, width - 2 * pad, state.px(72));
        y += state.px(76);
        let btn_w = (width - 2 * pad - state.px(8)) / 2;
        // Confirm on the right (RTL primary), cancel on the left.
        place(
            state.confirm_btn,
            width - pad - btn_w,
            y,
            btn_w,
            state.px(38),
        );
        place(state.cancel_btn, pad, y, btn_w, state.px(38));
        y += state.px(46);
    }

    // Bottom rows: input (+mic), then send/resume/stop.
    let buttons_h = state.px(38);
    let buttons_y = height - pad - buttons_h;
    let input_h = state.px(36);
    let input_y = buttons_y - state.px(8) - input_h;
    place(state.mic_btn, pad, input_y, state.px(88), input_h);
    let input_x = pad + state.px(96);
    place(
        state.input,
        input_x,
        input_y,
        width - pad - input_x,
        input_h,
    );

    // Buttons group on the left, leaving the bottom-right corner empty:
    // that is where the bubble was, so after a hover-expand the cursor
    // rests there and a quick click must not hit Send/Stop by accident.
    let send_w = state.px(92);
    place(state.send_btn, pad, buttons_y, send_w, buttons_h);
    let resume_w = state.px(110);
    place(
        state.resume_btn,
        pad + send_w + state.px(8),
        buttons_y,
        resume_w,
        buttons_h,
    );
    place(
        state.stop_btn,
        pad + send_w + state.px(8) + resume_w + state.px(8),
        buttons_y,
        state.px(92),
        buttons_h,
    );

    place(
        state.transcript_edit,
        pad,
        y,
        width - 2 * pad,
        input_y - state.px(8) - y,
    );
}

/// Resize/reposition the top level for bubble vs panel, set the window
/// region, toggle child visibility and the collapse timer.
fn apply_mode(state: &mut GuiState, focus_input: bool) {
    let expanded = state.panel.expanded;
    let (w, h) = if expanded {
        (state.px(PANEL_W), state.px(PANEL_H))
    } else {
        (state.px(BUBBLE), state.px(BUBBLE))
    };
    let work = work_area_at(state.anchor);
    let mut left = state.anchor.x - w;
    let mut top = state.anchor.y - h;
    // Clamp into the work area; the anchor follows the clamped corner so
    // collapsing lands where the panel's corner actually is.
    left = left.clamp(work.left, (work.right - w).max(work.left));
    top = top.clamp(work.top, (work.bottom - h).max(work.top));
    unsafe {
        SetWindowPos(state.hwnd, HWND_TOPMOST, left, top, w, h, SWP_NOACTIVATE);
    }
    state.anchor = POINT {
        x: left + w,
        y: top + h,
    };

    // Region coordinates are window-relative; the +1 covers the
    // exclusive right/bottom edge of the GDI region constructors.
    let region = unsafe {
        if expanded {
            let radius = state.px(36);
            CreateRoundRectRgn(0, 0, w + 1, h + 1, radius, radius)
        } else {
            CreateEllipticRgn(0, 0, w + 1, h + 1)
        }
    };
    if !region.is_null() {
        // SetWindowRgn takes ownership on success; delete on failure.
        if unsafe { SetWindowRgn(state.hwnd, region, 1) } == 0 {
            unsafe {
                DeleteObject(region);
            }
        }
    }

    for child in state.children() {
        if child.is_null() {
            continue;
        }
        let show = expanded
            && (child != state.note || !state.note.is_null())
            && (child != state.review_label
                && child != state.confirm_btn
                && child != state.cancel_btn
                || state.review_id.is_some());
        unsafe {
            ShowWindow(child, if show { SW_SHOWNA } else { SW_HIDE });
        }
    }
    if expanded {
        layout(state);
        unsafe {
            SetTimer(state.hwnd, TIMER_TICK, TICK_MS, None);
        }
    } else {
        unsafe {
            KillTimer(state.hwnd, TIMER_TICK);
        }
        state.outside_since = None;
    }
    unsafe {
        InvalidateRect(state.hwnd, null(), 1);
    }
    if expanded && focus_input {
        unsafe {
            SetForegroundWindow(state.hwnd);
            SetFocus(state.input);
        }
    }
}

/// Title, button labels and enablement for the current session state.
fn refresh_controls(state: &GuiState) {
    let mut title = title_line(state.state, state.voice_available());
    if state.state == SessionState::Listening && !state.hearing.trim().is_empty() {
        // Title box is narrow; keep the latest words, not the first
        // ones clipped silently (2026-12-21 review).
        let hearing = state.hearing.trim();
        let tail: String = hearing
            .chars()
            .rev()
            .take(38)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        title = if tail.chars().count() < hearing.chars().count() {
            format!("🎙 سامعك: …{tail}")
        } else {
            format!("🎙 سامعك: {hearing}")
        };
    }
    set_text(state.title, &title);
    set_text(
        state.pin_btn,
        if state.panel.pinned {
            "📌 مثبّت"
        } else {
            "📌 ثبّت"
        },
    );
    let mic_label = if state.state == SessionState::Listening && state.voice_available() {
        let bars = match state.mic_level {
            0..=4 => "▁",
            5..=19 => "▂",
            20..=44 => "▄",
            45..=74 => "▆",
            _ => "█",
        };
        format!("🎙 {bars} سامعك")
    } else {
        "🎙 صوت".to_string()
    };
    set_text(state.mic_btn, &mic_label);
    let terminated = state.state == SessionState::Terminated;
    let enable = |hwnd: HWND, on: bool| unsafe {
        EnableWindow(hwnd, i32::from(on));
        InvalidateRect(hwnd, null(), 1);
    };
    enable(state.input, !terminated);
    enable(state.send_btn, !terminated);
    enable(state.mic_btn, state.voice_available() && !terminated);
    enable(state.stop_btn, !terminated);
    enable(state.resume_btn, resume_enabled(state.state));
    let review_buttons = state.review_id.is_some() && !state.review_answered;
    enable(state.confirm_btn, review_buttons);
    enable(state.cancel_btn, review_buttons);
    unsafe {
        InvalidateRect(state.hwnd, null(), 1);
    }
}

/// Append a transcript chunk to the EDIT control and scroll to it.
fn append_transcript(state: &GuiState, chunk: &str) {
    if chunk.is_empty() {
        return;
    }
    let edit = state.transcript_edit;
    unsafe {
        let len = GetWindowTextLengthW(edit);
        if len > 300_000 {
            // Drop the older half so the control stays responsive.
            SendMessageW(edit, EM_SETSEL, 0, (len / 2) as LPARAM);
            SendMessageW(edit, EM_REPLACESEL, 0, wide("").as_ptr() as LPARAM);
        }
        let end = GetWindowTextLengthW(edit);
        SendMessageW(edit, EM_SETSEL, end as WPARAM, end as LPARAM);
        SendMessageW(
            edit,
            EM_REPLACESEL,
            0,
            wide(&chunk.replace('\n', "\r\n")).as_ptr() as LPARAM,
        );
        SendMessageW(edit, EM_SCROLLCARET, 0, 0);
    }
}

fn handle_update(state: &mut GuiState, update: GuiUpdate) {
    match update {
        GuiUpdate::State(next) => {
            state.state = next;
            if ends_reply(next) {
                let chunk = state.transcript.end_reply();
                append_transcript(state, &chunk);
            }
            if next != SessionState::Reviewing && state.review_id.is_some() {
                state.review_id = None;
                state.review_answered = false;
                state.panel.review_cleared();
                apply_mode(state, false);
            }
            if matches!(next, SessionState::Paused | SessionState::Terminated) {
                // A collapsed bubble must never hide a dead session.
                state.panel.attention_started();
                apply_mode(state, false);
                if !state.pause_note_seen {
                    let chunk = state.transcript.note(if next == SessionState::Paused {
                        "⏸ وقفت. دوس ▶ استئناف أو اكتب أمر جديد عشان أكمل."
                    } else {
                        "⛔ الجلسة انتهت (إيقاف أو دبل Esc). اقفل اللوحة وشغّل AlyDeskAi \
                         من جديد عشان تبدأ جلسة جديدة."
                    });
                    append_transcript(state, &chunk);
                }
                state.pause_note_seen = false;
                if next == SessionState::Terminated {
                    state.terminated_noted = true;
                }
            } else {
                state.panel.attention_cleared();
                state.pause_note_seen = false;
                state.terminated_noted = false;
            }
            refresh_controls(state);
        }
        GuiUpdate::ReplyDelta(delta) => {
            let chunk = state.transcript.reply_delta(&delta);
            append_transcript(state, &chunk);
        }
        GuiUpdate::UserDelta(delta) => {
            let chunk = state.transcript.user_delta(&delta);
            append_transcript(state, &chunk);
        }
        GuiUpdate::Note(note) => {
            if note.starts_with('⏸') || note.starts_with('⛔') {
                state.pause_note_seen = true;
                state.panel.attention_started();
                apply_mode(state, false);
            }
            let chunk = state.transcript.note(&note);
            append_transcript(state, &chunk);
        }
        GuiUpdate::ErrorNote(error) => {
            let chunk = state.transcript.error(&error);
            append_transcript(state, &chunk);
        }
        GuiUpdate::MicLevel(level) => {
            if level != state.mic_level {
                state.mic_level = level;
                refresh_controls(state);
            }
        }
        GuiUpdate::Partial(text) => {
            state.hearing = text;
            refresh_controls(state);
        }
        GuiUpdate::Review { review_id, summary } => {
            state.state = SessionState::Reviewing;
            state.review_id = Some(review_id);
            state.review_answered = false;
            set_text(
                state.review_label,
                &format!("⚠ محتاج تأكيدك قبل ما أنفذ:\n{summary}"),
            );
            state.panel.review_started();
            apply_mode(state, false);
            refresh_controls(state);
            // Bring it forward and focus the safe choice: stray Enter or
            // Space then cancels instead of confirming.
            unsafe {
                SetForegroundWindow(state.hwnd);
                SetFocus(state.cancel_btn);
            }
        }
    }
}

/// Send button / Enter in the input. Decided against the GUI's known
/// state for instant feedback; the async side re-checks authoritatively.
fn submit_local(state: &mut GuiState) {
    let text = get_text(state.input);
    match submit_action(state.state, &text) {
        SubmitAction::Empty => {}
        SubmitAction::BlockedReviewing => {
            let chunk = state
                .transcript
                .note("استنى تأكيدك على الخطوة اللي فوق الأول — الأمر لسه متبعتش.");
            append_transcript(state, &chunk);
        }
        SubmitAction::BlockedTerminated => {
            let chunk = state
                .transcript
                .note("الجلسة انتهت، الأمر متبعتش. شغّل AlyDeskAi من جديد.");
            append_transcript(state, &chunk);
        }
        SubmitAction::Send { .. } => {
            let text = text.trim().to_string();
            let chunk = state.transcript.user(&text);
            append_transcript(state, &chunk);
            set_text(state.input, "");
            state.panel.set_input_has_text(false);
            let _ = state.actions.send(GuiAction::Submit(text));
        }
    }
}

fn paint(state: &GuiState) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = unsafe { BeginPaint(state.hwnd, &mut ps) };
    if hdc.is_null() {
        return;
    }
    let mut client = RECT::default();
    unsafe {
        GetClientRect(state.hwnd, &mut client);
        FillRect(hdc, &client, state.brush_bg);
    }
    let (r, g, b) = status_rgb(state.state);
    if state.panel.expanded {
        // Status strip across the top; the rounded region clips corners.
        let strip = RECT {
            left: client.left,
            top: client.top,
            right: client.right,
            bottom: client.top + state.px(4).max(3),
        };
        let brush = unsafe { CreateSolidBrush(rgb(r, g, b)) };
        if !brush.is_null() {
            unsafe {
                FillRect(hdc, &strip, brush);
                DeleteObject(brush);
            }
        }
    } else {
        // Bubble: official AlyDeskAi icon clipped to the circle, with a
        // status-coloured ring so state stays visible at a glance.
        if !draw_bubble_icon(hdc, &client) {
            let brush = unsafe { CreateSolidBrush(rgb(r, g, b)) };
            if !brush.is_null() {
                unsafe {
                    let old_brush = SelectObject(hdc, brush);
                    let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
                    Ellipse(
                        hdc,
                        client.left + 1,
                        client.top + 1,
                        client.right - 1,
                        client.bottom - 1,
                    );
                    SelectObject(hdc, old_pen);
                    SelectObject(hdc, old_brush);
                    DeleteObject(brush);
                }
            }
            draw_centered_text(hdc, &client, "AI", state.font_bubble, (255, 255, 255));
        } else {
            let pen = unsafe { CreatePen(PS_SOLID, state.px(3).max(2), rgb(r, g, b)) };
            if !pen.is_null() {
                unsafe {
                    let old_pen = SelectObject(hdc, pen);
                    let old_brush = SelectObject(hdc, GetStockObject(NULL_BRUSH));
                    Ellipse(
                        hdc,
                        client.left + 2,
                        client.top + 2,
                        client.right - 2,
                        client.bottom - 2,
                    );
                    SelectObject(hdc, old_brush);
                    SelectObject(hdc, old_pen);
                    DeleteObject(pen);
                }
            }
        }
    }
    unsafe {
        EndPaint(state.hwnd, &ps);
    }
}

/// Decoded bubble icon, BGRA bottom-up for StretchDIBits, built once.
fn bubble_icon_bgra() -> Option<&'static (u32, u32, Vec<u8>)> {
    static ICON: std::sync::OnceLock<Option<(u32, u32, Vec<u8>)>> = std::sync::OnceLock::new();
    ICON.get_or_init(|| {
        let png = include_bytes!("../../assets/alydeskai-icon.png");
        let img = image::load_from_memory(png).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in (0..h).rev() {
            for x in 0..w {
                let p = img.get_pixel(x, y).0;
                bgra.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
            }
        }
        Some((w, h, bgra))
    })
    .as_ref()
}

fn draw_bubble_icon(hdc: HDC, client: &RECT) -> bool {
    let Some((w, h, bgra)) = bubble_icon_bgra() else {
        return false;
    };
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: *w as i32,
            biHeight: *h as i32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [RGBQUAD::default()],
    };
    unsafe {
        SetStretchBltMode(hdc, HALFTONE);
        StretchDIBits(
            hdc,
            client.left,
            client.top,
            client.right - client.left,
            client.bottom - client.top,
            0,
            0,
            *w as i32,
            *h as i32,
            bgra.as_ptr().cast(),
            &bmi,
            DIB_RGB_COLORS,
            SRCCOPY,
        ) != 0
    }
}

fn draw_centered_text(hdc: HDC, rect: &RECT, text: &str, font: HFONT, color: (u8, u8, u8)) {
    let wide = wide(text);
    let mut rect = *rect;
    unsafe {
        let old_font = if font.is_null() {
            null_mut()
        } else {
            SelectObject(hdc, font)
        };
        SetBkMode(hdc, TRANSPARENT as i32);
        SetTextColor(hdc, rgb(color.0, color.1, color.2));
        DrawTextW(
            hdc,
            wide.as_ptr(),
            -1,
            &mut rect,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_RTLREADING | DT_NOPREFIX,
        );
        if !old_font.is_null() {
            SelectObject(hdc, old_font);
        }
    }
}

/// Flat rounded owner-drawn buttons on the dark panel.
fn draw_button(state: &GuiState, item: &DRAWITEMSTRUCT) {
    let hdc = item.hDC;
    let rect = item.rcItem;
    unsafe {
        FillRect(hdc, &rect, state.brush_bg);
    }
    let disabled = item.itemState & ODS_DISABLED != 0;
    let pressed = item.itemState & ODS_SELECTED != 0;
    let base = match item.CtlID as usize {
        IDC_SEND => (47, 128, 237),
        IDC_STOP => (192, 57, 43),
        IDC_RESUME | IDC_CONFIRM => (39, 160, 90),
        IDC_CANCEL => (146, 64, 64),
        IDC_MIC if state.state == SessionState::Listening && state.voice_available() => {
            (64, 156, 255)
        }
        IDC_PIN if state.panel.pinned => (47, 128, 237),
        _ => COL_SURFACE,
    };
    let shade = |c: (u8, u8, u8), factor: f32| {
        (
            (f32::from(c.0) * factor) as u8,
            (f32::from(c.1) * factor) as u8,
            (f32::from(c.2) * factor) as u8,
        )
    };
    let bg = if disabled {
        shade(COL_SURFACE, 0.7)
    } else if pressed {
        shade(base, 0.75)
    } else {
        base
    };
    let brush = unsafe { CreateSolidBrush(rgb(bg.0, bg.1, bg.2)) };
    if !brush.is_null() {
        unsafe {
            let old_brush = SelectObject(hdc, brush);
            let old_pen = SelectObject(hdc, GetStockObject(NULL_PEN));
            let radius = state.px(16);
            RoundRect(
                hdc,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                radius,
                radius,
            );
            SelectObject(hdc, old_pen);
            SelectObject(hdc, old_brush);
            DeleteObject(brush);
        }
    }
    let text = get_text(item.hwndItem);
    let color = if disabled { COL_MUTED } else { COL_TEXT };
    draw_centered_text(hdc, &rect, &text, state.font_bold, color);
    if item.itemState & ODS_FOCUS != 0 && item.itemState & ODS_NOFOCUSRECT == 0 {
        let inset = state.px(3);
        let focus = RECT {
            left: rect.left + inset,
            top: rect.top + inset,
            right: rect.right - inset,
            bottom: rect.bottom - inset,
        };
        unsafe {
            DrawFocusRect(hdc, &focus);
        }
    }
}

/// Periodic check while expanded: stay topmost, and collapse once the
/// cursor has been outside for the grace period (unless the panel rules
/// keep it open). Checking the cursor here, rather than trusting
/// WM_MOUSELEAVE alone, covers moving between child controls.
fn tick(state: &mut GuiState) {
    if !state.panel.expanded || state.drag.is_some() {
        return;
    }
    unsafe {
        SetWindowPos(
            state.hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        );
    }
    let mut cursor = POINT::default();
    let mut rect = RECT::default();
    let inside = unsafe {
        GetCursorPos(&mut cursor) != 0
            && GetWindowRect(state.hwnd, &mut rect) != 0
            && cursor.x >= rect.left
            && cursor.x < rect.right
            && cursor.y >= rect.top
            && cursor.y < rect.bottom
    };
    if inside {
        state.outside_since = None;
        return;
    }
    let since = *state.outside_since.get_or_insert_with(Instant::now);
    if since.elapsed() >= COLLAPSE_GRACE && state.panel.leave_grace_elapsed() {
        apply_mode(state, false);
    }
}

fn arm_leave_tracking(hwnd: HWND) {
    let mut track = TRACKMOUSEEVENT {
        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        TrackMouseEvent(&mut track);
    }
}

fn quit(state: &GuiState) {
    let _ = state.actions.send(GuiAction::Quit);
    // DestroyWindow frees the state via WM_NCDESTROY; touch nothing after.
    unsafe {
        DestroyWindow(state.hwnd);
        PostQuitMessage(0);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            // SAFETY: lp points at the CREATESTRUCTW for this creation;
            // lpCreateParams is the boxed GuiState from create_window.
            let create = unsafe { &*(lp as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_NCDESTROY => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut GuiState;
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            if !ptr.is_null() {
                // SAFETY: ptr is the box stored at WM_NCCREATE, freed
                // exactly once here, on the owning thread, after the
                // children are gone.
                let mut state = unsafe { Box::from_raw(ptr) };
                state.cleanup_gdi();
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        _ => {}
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut GuiState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    // SAFETY: the box lives until WM_NCDESTROY; messages for this window
    // are only dispatched on the GUI thread, and handlers below never
    // hold the reference across a call that destroys the window (quit
    // returns immediately).
    let state = unsafe { &mut *ptr };

    match msg {
        WM_APP_UPDATE => {
            while let Ok(update) = state.updates.try_recv() {
                handle_update(state, update);
            }
            0
        }
        WM_COMMAND => {
            // The model is blind to this panel (excluded from
            // capture) yet its synthetic clicks land here: a click
            // aimed under the panel must never press Stop/Send/Mic
            // (Aly 2026-12-21 false stop). Only Aly's physical
            // input operates the panel.
            if crate::desktop::win32::is_own_input() {
                return 0;
            }
            let id = wp & 0xffff;
            let code = (wp >> 16) as u32;
            match (id, code) {
                (IDC_SEND, BN_CLICKED) => submit_local(state),
                (IDC_STOP, BN_CLICKED) => {
                    let _ = state.actions.send(GuiAction::Stop);
                }
                (IDC_RESUME, BN_CLICKED) => {
                    let _ = state.actions.send(GuiAction::Resume);
                }
                (IDC_MIC, BN_CLICKED) => {
                    let _ = state.actions.send(GuiAction::MicToggle);
                }
                (IDC_SETTINGS, BN_CLICKED) => {
                    super::settings::spawn();
                }
                (IDC_PIN, BN_CLICKED) => {
                    state.panel.toggle_pin();
                    refresh_controls(state);
                }
                (IDC_CONFIRM, BN_CLICKED) => {
                    if let Some(review_id) = state.review_id {
                        state.review_answered = true;
                        refresh_controls(state);
                        let _ = state.actions.send(GuiAction::Confirm(review_id));
                    }
                }
                (IDC_CANCEL, BN_CLICKED) => {
                    if let Some(review_id) = state.review_id {
                        state.review_answered = true;
                        refresh_controls(state);
                        let _ = state.actions.send(GuiAction::Cancel(review_id));
                    }
                }
                (IDC_CLOSE, BN_CLICKED) => {
                    quit(state);
                    return 0;
                }
                (IDC_INPUT, EN_CHANGE) => {
                    let has_text = !get_text(state.input).trim().is_empty();
                    state.panel.set_input_has_text(has_text);
                }
                _ => {}
            }
            0
        }
        WM_DRAWITEM => {
            // SAFETY: lp points at the DRAWITEMSTRUCT for this message.
            let item = unsafe { &*(lp as *const DRAWITEMSTRUCT) };
            draw_button(state, item);
            1
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let hdc = wp as HDC;
            let child = lp as HWND;
            let (text, bg, brush) = if child == state.review_label {
                (COL_AMBER, COL_REVIEW_BG, state.brush_review)
            } else if child == state.note {
                (COL_MUTED, COL_BG, state.brush_bg)
            } else if child == state.title {
                (COL_TEXT, COL_BG, state.brush_bg)
            } else {
                // Transcript (readonly: static message) and input.
                (COL_TEXT, COL_SURFACE, state.brush_surface)
            };
            unsafe {
                SetTextColor(hdc, rgb(text.0, text.1, text.2));
                SetBkColor(hdc, rgb(bg.0, bg.1, bg.2));
            }
            brush as LRESULT
        }
        WM_PAINT => {
            paint(state);
            0
        }
        WM_ERASEBKGND => 1,
        WM_MOUSEMOVE => {
            if let Some(drag) = state
                .drag
                .as_mut()
                .map(|d| (d.start_cursor, d.start_origin))
            {
                let (start_cursor, start_origin) = drag;
                let mut cursor = POINT::default();
                if unsafe { GetCursorPos(&mut cursor) } != 0 {
                    let dx = cursor.x - start_cursor.x;
                    let dy = cursor.y - start_cursor.y;
                    let moved = dx.abs() > DRAG_THRESHOLD || dy.abs() > DRAG_THRESHOLD;
                    if moved {
                        if let Some(drag) = &mut state.drag {
                            drag.moved = true;
                        }
                        let (w, h) = if state.panel.expanded {
                            (state.px(PANEL_W), state.px(PANEL_H))
                        } else {
                            (state.px(BUBBLE), state.px(BUBBLE))
                        };
                        let left = start_origin.x + dx;
                        let top = start_origin.y + dy;
                        unsafe {
                            SetWindowPos(state.hwnd, HWND_TOPMOST, left, top, w, h, SWP_NOACTIVATE);
                        }
                        state.anchor = POINT {
                            x: left + w,
                            y: top + h,
                        };
                    }
                }
            } else {
                arm_leave_tracking(hwnd);
                if !state.panel.expanded && state.panel.hover() {
                    apply_mode(state, false);
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            // The tick timer measures the actual grace period; make sure
            // it is running.
            if state.panel.expanded {
                unsafe {
                    SetTimer(hwnd, TIMER_TICK, TICK_MS, None);
                }
            }
            0
        }
        WM_LBUTTONDOWN => {
            // Drag from the bubble or any panel background. Clicks on
            // child controls never reach here.
            {
                let mut cursor = POINT::default();
                let mut rect = RECT::default();
                if unsafe { GetCursorPos(&mut cursor) } != 0
                    && unsafe { GetWindowRect(hwnd, &mut rect) } != 0
                {
                    state.drag = Some(Drag {
                        start_cursor: cursor,
                        start_origin: POINT {
                            x: rect.left,
                            y: rect.top,
                        },
                        moved: false,
                    });
                    unsafe {
                        SetCapture(hwnd);
                    }
                }
            }
            0
        }
        WM_LBUTTONUP => {
            if let Some(drag) = state.drag.take() {
                unsafe {
                    ReleaseCapture();
                }
                if drag.moved {
                    // Clamp back into the work area after a drag.
                    apply_mode(state, false);
                } else if state.panel.expanded {
                    let y = i32::from((lp >> 16) as i16);
                    if y < state.px(TITLE_H) {
                        unsafe {
                            SetForegroundWindow(hwnd);
                            SetFocus(state.input);
                        }
                    } else {
                        // Plain click on the panel background toggles pin.
                        state.panel.toggle_pin();
                        refresh_controls(state);
                    }
                } else {
                    state.panel.click_bubble();
                    apply_mode(state, true);
                    refresh_controls(state);
                }
            }
            0
        }
        WM_CAPTURECHANGED => {
            if lp as HWND != hwnd {
                state.drag = None;
            }
            0
        }
        WM_TIMER => {
            if wp == TIMER_TICK {
                tick(state);
            }
            0
        }
        WM_DPICHANGED => {
            let dpi = (wp & 0xffff) as u32;
            if dpi > 0 {
                state.scale = (dpi as f32 / 96.0).clamp(0.75, 3.0);
                refresh_fonts(state);
                apply_mode(state, false);
            }
            0
        }
        WM_DISPLAYCHANGE => {
            apply_mode(state, false);
            0
        }
        WM_CLOSE => {
            quit(state);
            0
        }
        WM_DESTROY => {
            unsafe {
                KillTimer(hwnd, TIMER_TICK);
                RemovePropW(hwnd, PILL_PROPERTY);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
