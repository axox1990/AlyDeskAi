//! In-memory display with the same actuation and observation rules as native displays.

use futures::stream;
use std::sync::Mutex;
use tokio::sync::broadcast;

use super::{driver::Held, *};

#[derive(Clone)]
pub struct FakeDesktop {
    core: Arc<DesktopCore>,
    state: Arc<Mutex<State>>,
    events: broadcast::Sender<InputEvent>,
}

struct State {
    monitors: Vec<MonitorInfo>,
    desktop: Rect,
    frame: RgbaImage,
    active_window: Option<WindowInfo>,
    pointer: (i32, i32),
    buttons: [bool; 2],
    recorded: Vec<Primitive>,
}

impl Default for FakeDesktop {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeDesktop {
    pub fn new() -> Self {
        Self::with_monitors(vec![MonitorInfo {
            id: "primary".into(),
            bounds: Rect {
                x: 0,
                y: 0,
                width: 1280,
                height: 720,
            },
            scale_factor: 1.0,
            primary: true,
        }])
        .unwrap()
    }

    pub fn with_monitors(monitors: Vec<MonitorInfo>) -> Result<Self, DesktopError> {
        let desktop = CoordinateMapper::new(monitors.clone())?.bounds(None)?;
        Ok(Self {
            core: Arc::default(),
            state: Arc::new(Mutex::new(State {
                monitors,
                desktop,
                frame: RgbaImage::new(desktop.width, desktop.height),
                active_window: None,
                pointer: (desktop.x, desktop.y),
                buttons: [false; 2],
                recorded: Vec::new(),
            })),
            events: broadcast::channel(256).0,
        })
    }

    pub fn set_monitors(&self, monitors: Vec<MonitorInfo>) -> Result<(), DesktopError> {
        let desktop = CoordinateMapper::new(monitors.clone())?.bounds(None)?;
        let mut state = self.state.lock().unwrap();
        state.monitors = monitors;
        state.desktop = desktop;
        state.frame = RgbaImage::new(desktop.width, desktop.height);
        Ok(())
    }

    pub fn set_frame(&self, frame: RgbaImage) -> Result<(), DesktopError> {
        let mut state = self.state.lock().unwrap();
        if frame.dimensions() != (state.desktop.width, state.desktop.height) {
            return Err(DesktopError::InvalidInput(format!(
                "frame {:?}",
                frame.dimensions()
            )));
        }
        state.frame = frame;
        Ok(())
    }

    pub fn set_active_window(&self, window: Option<WindowInfo>) {
        self.state.lock().unwrap().active_window = window;
    }

    pub fn observations(&self) -> Vec<Observation> {
        self.core.observations()
    }

    pub fn recorded(&self) -> Vec<Primitive> {
        self.state.lock().unwrap().recorded.clone()
    }

    pub fn held_buttons(&self) -> Vec<MouseButton> {
        self.core
            .held()
            .into_iter()
            .filter_map(|item| match item {
                Held::Button(button) => Some(button),
                _ => None,
            })
            .collect()
    }

    pub fn held_keys(&self) -> Vec<String> {
        self.core
            .held()
            .into_iter()
            .filter_map(|item| match item {
                Held::Key(key) => Some(key),
                _ => None,
            })
            .collect()
    }

    pub fn inject_physical(&self, kind: InputKind) {
        if let InputKind::Scroll { delta } = kind {
            self.core.wheel(delta);
        }
        self.inject(InputSource::Physical, kind);
    }

    pub fn inject_synthetic(&self, kind: InputKind) {
        self.inject(InputSource::Synthetic, kind);
    }

    fn inject(&self, source: InputSource, kind: InputKind) {
        let _ = self.events.send(InputEvent {
            source,
            kind,
            at: Instant::now(),
        });
    }
}

impl Driver for FakeDesktop {
    fn core(&self) -> &DesktopCore {
        &self.core
    }

    fn monitors(&self) -> Result<Vec<MonitorInfo>, DesktopError> {
        Ok(self.state.lock().unwrap().monitors.clone())
    }

    fn capture(&self, bounds: Rect) -> Result<RgbaImage, DesktopError> {
        let s = self.state.lock().unwrap();
        if bounds == s.desktop {
            return Ok(s.frame.clone());
        }
        let x = bounds.x.abs_diff(s.desktop.x);
        let y = bounds.y.abs_diff(s.desktop.y);
        if !s.monitors.iter().any(|m| m.bounds == bounds) {
            return Err(DesktopError::Backend("capture geometry".into()));
        }
        Ok(image::imageops::crop_imm(&s.frame, x, y, bounds.width, bounds.height).to_image())
    }

    fn active_window(&self) -> Result<Option<WindowInfo>, DesktopError> {
        Ok(self.state.lock().unwrap().active_window.clone())
    }

    fn pointer(&self) -> Result<Option<(i32, i32, bool, bool)>, DesktopError> {
        let s = self.state.lock().unwrap();
        Ok(Some((s.pointer.0, s.pointer.1, s.buttons[0], s.buttons[1])))
    }

    fn move_to(&self, x: i32, y: i32) -> Result<(), DesktopError> {
        let (old_x, old_y) = std::mem::replace(&mut self.state.lock().unwrap().pointer, (x, y));
        self.inject_synthetic(InputKind::Motion {
            dx: f64::from(x) - f64::from(old_x),
            dy: f64::from(y) - f64::from(old_y),
        });
        Ok(())
    }

    fn button(&self, button: MouseButton, pressed: bool) -> Result<(), DesktopError> {
        match button {
            MouseButton::Left => self.state.lock().unwrap().buttons[0] = pressed,
            MouseButton::Right => self.state.lock().unwrap().buttons[1] = pressed,
            MouseButton::Middle => {}
        }
        self.inject_synthetic(InputKind::Button {
            button,
            pressed,
            on_overlay: false,
        });
        Ok(())
    }

    fn wheel(&self, delta: i32) -> Result<(), DesktopError> {
        self.inject_synthetic(InputKind::Scroll { delta });
        Ok(())
    }

    fn key(&self, key: &str, pressed: bool) -> Result<(), DesktopError> {
        self.inject_synthetic(InputKind::Key {
            key: key.into(),
            pressed,
        });
        Ok(())
    }

    async fn type_text(&self, text: &str) -> Result<(), DesktopError> {
        driver::type_chars(text, |ch| {
            let key = ch.to_string();
            self.key(&key, true)?;
            self.key(&key, false)
        })
        .await
    }

    fn input_events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        Box::pin(stream::unfold(
            self.events.subscribe(),
            |mut rx| async move {
                loop {
                    match rx.recv().await {
                        Ok(event) => return Some((Ok(event), rx)),
                        Err(broadcast::error::RecvError::Closed) => return None,
                        // Lagged only lost some events; resync, don't kill
                        // the session.
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            crate::diag::log(&format!(
                                "input_stream_lagged_resync skipped={skipped}"
                            ));
                        }
                    }
                }
            },
        ))
    }

    fn caps(&self) -> Capabilities {
        Capabilities {
            capture: true,
            capture_exclusion: true,
            input_injection: true,
            physical_input_monitoring: true,
        }
    }

    fn record(&self, primitive: Primitive) {
        self.state.lock().unwrap().recorded.push(primitive);
    }
}
