//! Conversation and MCP discovery without an X server. No simulated screen or input.
use alydeskai::desktop::{
    Capabilities, CaptureRequest, DesktopBackend, DesktopError, InputEvent, Observation, Primitive,
    Receipt,
};
use futures::{future::BoxFuture, stream::BoxStream};
use tokio_util::sync::CancellationToken;

pub struct NoDisplay;

fn unavailable() -> DesktopError {
    DesktopError::Unavailable("Set DISPLAY to an X11 session for desktop actions.".into())
}

impl DesktopBackend for NoDisplay {
    fn observe(&self, _: CaptureRequest) -> BoxFuture<'_, Result<Observation, DesktopError>> {
        Box::pin(async { Err(unavailable()) })
    }

    fn apply(
        &self,
        _: u64,
        _: Primitive,
        _: CancellationToken,
    ) -> BoxFuture<'_, Result<Receipt, DesktopError>> {
        Box::pin(async { Err(unavailable()) })
    }

    fn events(&self) -> BoxStream<'static, Result<InputEvent, DesktopError>> {
        Box::pin(futures::stream::pending())
    }

    fn release_all_inputs(&self) -> BoxFuture<'_, Result<(), DesktopError>> {
        Box::pin(async { Ok(()) })
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
}
