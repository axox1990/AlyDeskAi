//! First-run API-key setup screen, reused from Settings (⚙ in the
//! bubble). One window, standard Win32 controls: a password EDIT + test
//! button per provider (Gemini, NVIDIA, DeepSeek, OpenAI, custom), the
//! custom endpoint/model fields, default-provider and voice-provider
//! pickers, and Save. Keys go to the OS credential store via
//! [`crate::keys`]; they are never shown, logged or written to a file
//! by this window. An empty field leaves the stored key untouched.

use std::{
    ptr::{null, null_mut},
    sync::atomic::{AtomicBool, Ordering},
};

use windows_sys::{
    Win32::{
        Foundation::{
            ERROR_CLASS_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
        },
        Graphics::Gdi::{
            CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, DEFAULT_CHARSET, DEFAULT_PITCH,
            DeleteObject, FF_DONTCARE, HFONT, OUT_DEFAULT_PRECIS,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::EM_SETCUEBANNER,
            HiDpi::{
                DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
                SetThreadDpiAwarenessContext,
            },
            WindowsAndMessaging::{
                BN_CLICKED, CREATESTRUCTW, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW,
                DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL, ES_PASSWORD, GWLP_USERDATA,
                GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW,
                GetWindowTextW, IDC_ARROW, LoadCursorW, MSG, PostMessageW, PostQuitMessage,
                RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, SendMessageW,
                SetForegroundWindow, SetPropW, SetWindowDisplayAffinity, SetWindowLongPtrW,
                SetWindowTextW, ShowWindow, TranslateMessage, UnregisterClassW,
                WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CLOSE, WM_COMMAND, WM_DESTROY, WM_NCCREATE,
                WM_NCDESTROY, WM_SETFONT, WNDCLASSW, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE,
                WS_EX_RIGHT, WS_EX_RTLREADING, WS_EX_TOPMOST, WS_MINIMIZEBOX, WS_OVERLAPPED,
                WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
            },
        },
    },
    core::{PCWSTR, w},
};

use crate::keys::{self, Provider, Settings};

const CLASS: PCWSTR = w!("AlyDeskAi.Settings");
const PILL_PROPERTY: PCWSTR = w!("DeskDive.Pill");
const WM_TEST_RESULT: u32 = WM_APP + 7;
const IDC_TEST_BASE: usize = 200;
const IDC_SAVE: usize = 300;
const IDC_CLOSE: usize = 301;
const IDC_DEFAULT_PROVIDER: usize = 302;
const IDC_VOICE_PROVIDER: usize = 303;

static SETTINGS_OPEN: AtomicBool = AtomicBool::new(false);

/// Open Settings on its own thread (gear button in the bubble).
pub(super) fn spawn() {
    if SETTINGS_OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::Builder::new()
        .name("alydeskai-settings".to_string())
        .spawn(|| {
            run_blocking();
            SETTINGS_OPEN.store(false, Ordering::SeqCst);
        })
        .ok();
}

/// Blocking first-run setup: returns when the window closes.
pub(super) fn run_blocking() {
    let previous_dpi =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    match create_window() {
        Ok(hwnd) => {
            unsafe {
                ShowWindow(hwnd, SW_SHOW);
                SetForegroundWindow(hwnd);
            }
            let mut msg = MSG::default();
            loop {
                let result = unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) };
                if result <= 0 {
                    break;
                }
                unsafe {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            unsafe {
                UnregisterClassW(CLASS, GetModuleHandleW(null()));
            }
        }
        Err(error) => {
            tracing::warn!("settings window failed: {error}");
            crate::diag::log("settings_window_failed");
        }
    }
    if !previous_dpi.is_null() {
        unsafe {
            SetThreadDpiAwarenessContext(previous_dpi);
        }
    }
}

struct SettingsState {
    hwnd: HWND,
    edits: [HWND; 5],
    statuses: [HWND; 5],
    endpoint_edit: HWND,
    model_edit: HWND,
    default_btn: HWND,
    voice_btn: HWND,
    footer: HWND,
    settings: Settings,
    font: HFONT,
    font_bold: HFONT,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn set_text(hwnd: HWND, text: &str) {
    let wide = wide(text);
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

fn make_font(scale: f32, points: f32, weight: i32) -> HFONT {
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

#[allow(clippy::too_many_arguments)]
fn child(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: usize,
    font: HFONT,
) -> HWND {
    let text_wide = wide(text);
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class,
            text_wide.as_ptr(),
            style,
            x,
            y,
            w,
            h,
            parent,
            id as _,
            GetModuleHandleW(null()),
            null(),
        )
    };
    if !hwnd.is_null() {
        unsafe {
            SetPropW(hwnd, PILL_PROPERTY, hwnd as HANDLE);
            if !font.is_null() {
                SendMessageW(hwnd, WM_SETFONT, font as WPARAM, 1);
            }
        }
    }
    hwnd
}

fn default_label(settings: &Settings) -> String {
    let name = match settings.default_provider.as_deref() {
        Some("gemini") => "Gemini",
        Some("nvidia") => "NVIDIA",
        Some("deepseek") => "DeepSeek",
        Some("openai") => "OpenAI",
        Some("custom") => "مزود مخصص",
        _ => "تلقائي",
    };
    format!("المزود الافتراضي: {name}  ▸")
}

fn voice_label(settings: &Settings) -> String {
    let name = match settings.voice_provider.as_deref() {
        Some("none") => "بدون صوت",
        _ => "Gemini",
    };
    format!("مزود الصوت: {name}  ▸")
}

fn create_window() -> Result<HWND, String> {
    let instance = unsafe { GetModuleHandleW(null()) };
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wndproc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        lpszClassName: CLASS,
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0
        && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS
    {
        return Err("RegisterClassW failed".into());
    }

    let settings = Settings::load();
    let state = Box::new(SettingsState {
        hwnd: null_mut(),
        edits: [null_mut(); 5],
        statuses: [null_mut(); 5],
        endpoint_edit: null_mut(),
        model_edit: null_mut(),
        default_btn: null_mut(),
        voice_btn: null_mut(),
        footer: null_mut(),
        settings,
        font: null_mut(),
        font_bold: null_mut(),
    });
    let state_ptr = Box::into_raw(state);

    // Logical client size. The window itself must be created at the
    // DPI-scaled physical size: creating it at the logical size while
    // laying children out scaled pushed the RTL labels and the Save
    // row outside the visible window on scaled displays.
    let width = 660;
    let height = 716;
    let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(320);
    let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(320);
    let system_dpi = unsafe { GetDpiForSystem() };
    let dpi_scale = if system_dpi > 0 {
        (system_dpi as f32 / 96.0).clamp(0.75, 3.0)
    } else {
        1.0
    };
    // Never let the scaled window exceed the screen: shrink the layout
    // scale instead so every row, including Save, stays visible.
    let fit_scale = ((screen_w - 32) as f32 / width as f32)
        .min((screen_h - 32) as f32 / height as f32)
        .max(0.5);
    let scale = dpi_scale.min(fit_scale);
    let physical_w = (width as f32 * scale).round() as i32;
    let physical_h = (height as f32 * scale).round() as i32;
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST,
            CLASS,
            w!("AlyDeskAi — إعداد مفاتيح API"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            ((screen_w - physical_w) / 2).max(0),
            ((screen_h - physical_h) / 2).max(0),
            physical_w,
            physical_h,
            null_mut(),
            null_mut(),
            instance,
            state_ptr.cast(),
        )
    };
    if hwnd.is_null() {
        drop(unsafe { Box::from_raw(state_ptr) });
        return Err("CreateWindowExW failed".into());
    }

    let state = unsafe { &mut *state_ptr };
    state.hwnd = hwnd;
    unsafe {
        SetPropW(hwnd, PILL_PROPERTY, hwnd as HANDLE);
        // The setup screen must never appear in model screenshots.
        SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
    }
    // Layout scale matches the physical window size computed above.
    let _ = unsafe { GetDpiForWindow(hwnd) };
    let px = |logical: i32| (logical as f32 * scale).round() as i32;
    state.font = make_font(scale, 11.0, 400);
    state.font_bold = make_font(scale, 11.0, 600);
    let font = state.font;
    let bold = state.font_bold;
    let rtl = WS_EX_RTLREADING | WS_EX_RIGHT;
    let pad = px(16);
    let inner = px(width) - 2 * pad;

    child(
        hwnd,
        w!("STATIC"),
        "حط مفاتيح API بتاعتك هنا. بتتحفظ في خزنة ويندوز الآمنة (Credential Manager)، مش في ملف نصي، ومش بتظهر في اللوج. الخانة الفاضية معناها سيب المحفوظ زي ما هو.",
        WS_CHILD | WS_VISIBLE,
        rtl,
        pad,
        px(10),
        inner,
        px(48),
        0,
        font,
    );

    let mut y = px(64);
    for (index, provider) in Provider::ALL.into_iter().enumerate() {
        child(
            hwnd,
            w!("STATIC"),
            provider.label(),
            WS_CHILD | WS_VISIBLE,
            0,
            pad,
            y,
            inner,
            px(20),
            0,
            bold,
        );
        y += px(22);
        let test_w = px(84);
        let edit = child(
            hwnd,
            w!("EDIT"),
            "",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | (ES_AUTOHSCROLL as u32) | (ES_PASSWORD as u32),
            WS_EX_CLIENTEDGE,
            pad + test_w + px(8),
            y,
            inner - test_w - px(8),
            px(30),
            0,
            font,
        );
        let cue = wide(if keys::has_stored_key(provider) {
            "محفوظ ✓ — سيبه فاضي لو مش هتغيره"
        } else {
            "حط المفتاح هنا"
        });
        unsafe {
            SendMessageW(edit, EM_SETCUEBANNER, 1, cue.as_ptr() as LPARAM);
        }
        child(
            hwnd,
            w!("BUTTON"),
            "اختبار",
            WS_CHILD | WS_VISIBLE | WS_TABSTOP,
            0,
            pad,
            y,
            test_w,
            px(30),
            IDC_TEST_BASE + index,
            bold,
        );
        state.edits[index] = edit;
        y += px(32);
        state.statuses[index] = child(
            hwnd,
            w!("STATIC"),
            "",
            WS_CHILD | WS_VISIBLE,
            rtl,
            pad,
            y,
            inner,
            px(16),
            0,
            font,
        );
        y += px(18);
        if provider == Provider::Custom {
            state.endpoint_edit = child(
                hwnd,
                w!("EDIT"),
                state.settings.custom_endpoint.as_deref().unwrap_or(""),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | (ES_AUTOHSCROLL as u32),
                WS_EX_CLIENTEDGE,
                pad,
                y,
                inner,
                px(30),
                0,
                font,
            );
            let cue = wide("عنوان المزود المخصص — مثال https://router.example/v1");
            unsafe {
                SendMessageW(
                    state.endpoint_edit,
                    EM_SETCUEBANNER,
                    1,
                    cue.as_ptr() as LPARAM,
                );
            }
            y += px(34);
            state.model_edit = child(
                hwnd,
                w!("EDIT"),
                state.settings.custom_model.as_deref().unwrap_or(""),
                WS_CHILD | WS_VISIBLE | WS_TABSTOP | (ES_AUTOHSCROLL as u32),
                WS_EX_CLIENTEDGE,
                pad,
                y,
                inner,
                px(30),
                0,
                font,
            );
            let cue = wide("اسم الموديل عند المزود المخصص");
            unsafe {
                SendMessageW(state.model_edit, EM_SETCUEBANNER, 1, cue.as_ptr() as LPARAM);
            }
            y += px(38);
        }
    }

    let half = (inner - px(8)) / 2;
    state.default_btn = child(
        hwnd,
        w!("BUTTON"),
        &default_label(&state.settings),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        0,
        pad + half + px(8),
        y,
        half,
        px(36),
        IDC_DEFAULT_PROVIDER,
        bold,
    );
    state.voice_btn = child(
        hwnd,
        w!("BUTTON"),
        &voice_label(&state.settings),
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        0,
        pad,
        y,
        half,
        px(36),
        IDC_VOICE_PROVIDER,
        bold,
    );
    y += px(46);
    child(
        hwnd,
        w!("STATIC"),
        "الصوت محتاج Gemini دايمًا. دوس على زرار المزود عشان تبدّل.",
        WS_CHILD | WS_VISIBLE,
        rtl,
        pad,
        y,
        inner,
        px(20),
        0,
        font,
    );
    y += px(28);
    child(
        hwnd,
        w!("BUTTON"),
        "حفظ وموافق ✓",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        0,
        pad + half + px(8),
        y,
        half,
        px(42),
        IDC_SAVE,
        bold,
    );
    child(
        hwnd,
        w!("BUTTON"),
        "إغلاق",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP,
        0,
        pad,
        y,
        half,
        px(42),
        IDC_CLOSE,
        bold,
    );
    y += px(52);
    state.footer = child(
        hwnd,
        w!("STATIC"),
        "",
        WS_CHILD | WS_VISIBLE,
        rtl,
        pad,
        y,
        inner,
        px(36),
        0,
        font,
    );
    Ok(hwnd)
}

fn save(state: &mut SettingsState) -> bool {
    let mut saved = 0;
    let mut errors: Vec<String> = Vec::new();
    for (index, provider) in Provider::ALL.into_iter().enumerate() {
        let key = get_text(state.edits[index]);
        if key.trim().is_empty() {
            continue;
        }
        match keys::store_key(provider, &key) {
            Ok(()) => {
                saved += 1;
                set_text(state.edits[index], "");
                set_text(state.statuses[index], "اتحفظ ✓");
            }
            Err(error) => errors.push(format!("{}: {error}", provider.label())),
        }
    }
    let endpoint = get_text(state.endpoint_edit);
    state.settings.custom_endpoint =
        (!endpoint.trim().is_empty()).then(|| endpoint.trim().to_string());
    let model = get_text(state.model_edit);
    state.settings.custom_model = (!model.trim().is_empty()).then(|| model.trim().to_string());
    state.settings.setup_done = true;
    if let Err(error) = state.settings.save() {
        errors.push(error);
    }
    // Counts only — never key values.
    crate::diag::log(&format!("settings_saved keys_saved={saved}"));
    if errors.is_empty() {
        set_text(state.footer, "اتحفظت ✅");
        true
    } else {
        set_text(state.footer, &format!("⚠ {}", errors.join("؛ ")));
        false
    }
}

fn test(state: &mut SettingsState, index: usize) {
    let provider = Provider::ALL[index];
    let typed = get_text(state.edits[index]);
    let key = if typed.trim().is_empty() {
        // Test the stored key without ever showing it.
        match keys::stored_key(provider.env_var()) {
            Some(key) => key,
            None => {
                set_text(state.statuses[index], "مفيش مفتاح محفوظ ولا مكتوب");
                return;
            }
        }
    } else {
        typed
    };
    let endpoint = get_text(state.endpoint_edit);
    set_text(state.statuses[index], "بيختبر…");
    let hwnd = state.hwnd as isize;
    std::thread::spawn(move || {
        let result = tokio::runtime::Runtime::new()
            .map_err(|e| format!("مش قادر أشغل الاختبار: {e}"))
            .and_then(|runtime| {
                runtime.block_on(keys::test_key(
                    provider,
                    &key,
                    (!endpoint.trim().is_empty()).then_some(endpoint.trim()),
                ))
            });
        let message = match result {
            Ok(ok) => ok,
            Err(error) => format!("⚠ {error}"),
        };
        let boxed = Box::into_raw(Box::new(message));
        unsafe {
            PostMessageW(hwnd as HWND, WM_TEST_RESULT, index, boxed as LPARAM);
        }
    });
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            let create = unsafe { &*(lp as *const CREATESTRUCTW) };
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_NCDESTROY => {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut SettingsState;
            unsafe {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            }
            if !ptr.is_null() {
                let state = unsafe { Box::from_raw(ptr) };
                unsafe {
                    if !state.font.is_null() {
                        DeleteObject(state.font);
                    }
                    if !state.font_bold.is_null() {
                        DeleteObject(state.font_bold);
                    }
                }
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        _ => {}
    }
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut SettingsState;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
    }
    let state = unsafe { &mut *ptr };
    match msg {
        WM_COMMAND => {
            let id = wp & 0xffff;
            let code = (wp >> 16) as u32;
            if code == BN_CLICKED {
                match id {
                    IDC_SAVE => {
                        // "حفظ وموافق": save, then close so setup can
                        // continue. On error stay open showing why.
                        if save(state) {
                            unsafe {
                                DestroyWindow(hwnd);
                            }
                        }
                    }
                    IDC_CLOSE => unsafe {
                        DestroyWindow(hwnd);
                    },
                    IDC_DEFAULT_PROVIDER => {
                        let order = [
                            None,
                            Some("gemini"),
                            Some("nvidia"),
                            Some("deepseek"),
                            Some("openai"),
                            Some("custom"),
                        ];
                        let current = order
                            .iter()
                            .position(|o| *o == state.settings.default_provider.as_deref())
                            .unwrap_or(0);
                        state.settings.default_provider =
                            order[(current + 1) % order.len()].map(str::to_string);
                        let label = default_label(&state.settings);
                        set_text(state.default_btn, &label);
                    }
                    IDC_VOICE_PROVIDER => {
                        state.settings.voice_provider =
                            if state.settings.voice_provider.as_deref() == Some("none") {
                                Some("gemini".into())
                            } else {
                                Some("none".into())
                            };
                        let label = voice_label(&state.settings);
                        set_text(state.voice_btn, &label);
                    }
                    id if (IDC_TEST_BASE..IDC_TEST_BASE + 5).contains(&id) => {
                        test(state, id - IDC_TEST_BASE);
                    }
                    _ => {}
                }
            }
            0
        }
        WM_TEST_RESULT => {
            let index = wp;
            if index < 5 && lp != 0 {
                let message = unsafe { Box::from_raw(lp as *mut String) };
                set_text(state.statuses[index], &message);
            }
            0
        }
        WM_CLOSE => {
            unsafe {
                DestroyWindow(hwnd);
            }
            0
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
