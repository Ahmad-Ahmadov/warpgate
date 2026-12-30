//! Protocol-agnostic types for graphical (desktop) sessions such as VNC and RDP.
//!
//! Both the native proxy and the in-browser client paths normalise their backend
//! protocol into these events/inputs so that a single renderer and a single
//! recording format can serve every desktop protocol.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use bytes::Bytes;
use tokio::sync::mpsc::{Receiver, Sender, UnboundedSender};
use warpgate_common::{UserFacingReason, WarpgateError, io_connect_reason};

pub const DESKTOP_INPUT_CHANNEL_CAPACITY: usize = 256;

pub const MAX_CLIPBOARD_BYTES: usize = 10 * 1024 * 1024;

pub const MAX_DESKTOP_DIM: u16 = 8192;

/// Largest framebuffer, at four bytes a pixel, a desktop session is sized to.
pub const MAX_DESKTOP_FRAME_BYTES: usize = 64 * 1024 * 1024;

/// The desktop a viewer asks a target for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopViewport {
    /// Size in the pixels of the viewer's screen.
    pub width: u16,
    pub height: u16,
    /// The screen's UI scaling in percent, 100 for none. The target applies it, so that
    /// text keeps its expected size while being drawn with all of the screen's pixels.
    pub scale: u16,
}

impl DesktopViewport {
    /// The range RDP takes a desktop scale factor in.
    pub const MIN_SCALE: u16 = 100;
    pub const MAX_SCALE: u16 = 500;

    /// A browser zoomed out has fewer screen pixels than CSS pixels, down to this.
    const MIN_BROWSER_SCALE: u16 = 50;

    pub const fn unscaled(width: u16, height: u16) -> Self {
        Self {
            width,
            height,
            scale: Self::MIN_SCALE,
        }
    }

    /// From what a browser measures: its desktop area in CSS pixels, and the screen pixels
    /// per CSS pixel in percent (`devicePixelRatio` x 100; `None` from a browser that does
    /// not say, which is 100). A desktop that would be too large in screen pixels is left
    /// in CSS pixels, unscaled.
    pub fn from_browser(width: u16, height: u16, scale: Option<u16>) -> Self {
        let scale = scale
            .unwrap_or(Self::MIN_SCALE)
            .clamp(Self::MIN_BROWSER_SCALE, Self::MAX_SCALE);
        let pixels = |css: u16| {
            u16::try_from(u32::from(css) * u32::from(scale) / 100)
                .ok()
                .filter(|pixels| *pixels <= MAX_DESKTOP_DIM)
        };
        match (pixels(width), pixels(height)) {
            (Some(w), Some(h))
                if usize::from(w) * usize::from(h) * 4 <= MAX_DESKTOP_FRAME_BYTES =>
            {
                Self {
                    width: w,
                    height: h,
                    scale: scale.max(Self::MIN_SCALE),
                }
            }
            _ => Self::unscaled(width, height),
        }
    }
}

pub const fn check_desktop_size(width: u16, height: u16) -> Result<(), DesktopConnectionError> {
    if width > MAX_DESKTOP_DIM || height > MAX_DESKTOP_DIM {
        return Err(DesktopConnectionError::OversizedDesktop { width, height });
    }
    Ok(())
}

/// The longest prefix of `text` that fits in `max` bytes, cut on a char boundary.
pub fn truncate_clipboard_contents(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or("")
}

pub fn truncate_clipboard_contents_in_place(text: &mut String, max: usize) {
    let end = truncate_clipboard_contents(text, max).len();
    text.truncate(end);
}

// a simple Sync flip (but no flop) for interactive logon tracking
#[derive(Debug, Clone)]
pub struct LogonState(Arc<AtomicBool>);

impl LogonState {
    pub fn at_logon_screen() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }

    pub fn logged_on() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn mark_logged_on(&self) {
        self.0.store(false, Ordering::Relaxed);
    }

    pub fn still_at_logon_screen(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

/// Handles for driving a backend desktop client (RDP / VNC) running on its own task.
pub struct DesktopClientHandles {
    /// Normalised desktop events produced by the backend.
    pub event_rx: Receiver<DesktopEvent>,
    /// Inputs to forward to the backend.
    pub input_tx: Sender<DesktopInput>,
    /// Signal the backend task to disconnect and stop.
    pub abort_tx: UnboundedSender<()>,

    pub logon_state: LogonState,
}

/// A rectangular region of the remote framebuffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DesktopRect {
    pub x: u16,
    pub y: u16,
    pub width: u16,
    pub height: u16,
}

/// Connection lifecycle state of a desktop backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopState {
    Connecting,
    Connected,
    Disconnected,
}

/// An event produced by a desktop backend (server -> client direction).
///
/// Pixel data in [`DesktopEvent::RawImage`] is decoded server-side into 32-bit
/// BGRA, so the consumer (browser canvas or recorder) does not need protocol
/// knowledge.
#[derive(Debug, Clone)]
pub enum DesktopEvent {
    /// Connection state change.
    State(DesktopState),
    /// The remote desktop resolution changed.
    Resize { width: u16, height: u16 },
    /// A region updated with raw BGRA pixels (`width * height * 4` bytes).
    RawImage { rect: DesktopRect, data: Bytes },
    /// A region updated with a JPEG-encoded image.
    JpegImage { rect: DesktopRect, data: Bytes },
    /// A region updated with a lossless PNG.
    PngImage { rect: DesktopRect, data: Bytes },
    /// A region was copied from elsewhere in the framebuffer.
    CopyRect {
        dst: DesktopRect,
        src_x: u16,
        src_y: u16,
    },
    /// The mouse cursor shape changed (BGRA pixels, top row first, for `rect`). As in RFB,
    /// `rect.x` and `rect.y` are the hotspot rather than a position.
    Cursor { rect: DesktopRect, data: Bytes },
    /// The mouse cursor reverted to the viewer's own default arrow.
    CursorDefault,
    /// The mouse cursor was hidden.
    CursorHidden,
    /// The remote clipboard contents changed.
    Clipboard(String),
    /// The remote rang the bell.
    Bell,
    /// The backend failed. Its `Display` may name server-side details, so a viewer is only
    /// ever shown the [`UserFacingReason`].
    Error(Arc<DesktopConnectionError>),
}

/// Deadline for the TCP connect to a desktop target.
pub const DESKTOP_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Deadline for the protocol handshake with a desktop target (for RDP this includes TLS and
/// CredSSP, which may reach out to a KDC). Without it a target that accepts the TCP connection
/// but stalls mid-handshake would wedge the session forever with no event to report.
pub const DESKTOP_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);

/// Run one step of connecting to a desktop target under `deadline`. An overrun is reported
/// as a timed-out connection.
pub async fn within_deadline<T>(
    deadline: Duration,
    step: impl Future<Output = Result<T, DesktopConnectionError>>,
) -> Result<T, DesktopConnectionError> {
    tokio::time::timeout(deadline, step)
        .await
        .unwrap_or_else(|_| {
            Err(DesktopConnectionError::Io(
                std::io::ErrorKind::TimedOut.into(),
            ))
        })
}

#[derive(Debug, thiserror::Error)]
pub enum DesktopConnectionError {
    #[error(transparent)]
    Warpgate(#[from] WarpgateError),
    #[error("connecting to the target")]
    Io(#[source] std::io::Error),
    #[error("TLS upgrade")]
    Tls(#[source] anyhow::Error),
    #[error("target rejected the credentials")]
    TargetRejectedCredentials(#[source] anyhow::Error),
    #[error("protocol handshake")]
    Handshake(#[source] anyhow::Error),
    #[error("session")]
    Session(#[source] anyhow::Error),
    #[error(
        "target reported a {width}x{height} desktop, above the {MAX_DESKTOP_DIM} per-edge limit"
    )]
    OversizedDesktop { width: u16, height: u16 },
    /// The target logged the session on as an account the user may not use there (one typed
    /// into the target's own sign-in screen, say), so Warpgate ended it.
    #[error("the target logged on as {reported}, an account the user may not use there")]
    LogonAccountRefused { reported: String },
}

impl UserFacingReason for DesktopConnectionError {
    fn user_facing_reason(&self) -> String {
        match self {
            Self::Warpgate(e) => e.user_facing_reason(),
            Self::Io(e) => io_connect_reason(e).into(),
            Self::Tls(_) => "TLS negotiation with the target failed".into(),
            Self::TargetRejectedCredentials(_) => "Target rejected the credentials".into(),
            Self::Handshake(_) => "Protocol negotiation with the target failed".into(),
            Self::Session(_) => "The target session failed".into(),
            Self::OversizedDesktop { .. } => "Target reported an unsupported desktop size".into(),
            Self::LogonAccountRefused { reported } => format!(
                "Windows signed in as {reported}, which you may not use on this target, so the session was ended. Sign in only as the account Warpgate connected you with."
            ),
        }
    }
}

/// A physical key position: a PC/AT set-1 "make" code, with `extended` marking the
/// `E0` prefix that distinguishes e.g. the nav cluster from the numeric keypad.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scancode {
    pub code: u8,
    pub extended: bool,
}

/// An input sent to a desktop backend (client -> server direction).
#[derive(Debug, Clone)]
pub enum DesktopInput {
    /// Pointer moved / button state changed. `buttons` is a button mask
    /// (bit 0 = left, bit 1 = middle, bit 2 = right, ...).
    Pointer { x: u16, y: u16, buttons: u8 },
    /// A key was pressed or released. Viewers report the key in whichever forms they
    /// know: `keysym` is the character the key produces under the *viewer's* keyboard
    /// layout, `scancode` is the layout-independent physical key position. Backends use
    /// the form their protocol speaks — RDP the scancode, so the *target's* layout
    /// decides the character; VNC the keysym, since RFB has no scancode input.
    Key {
        keysym: Option<u32>,
        scancode: Option<Scancode>,
        down: bool,
    },
    /// Mouse wheel scrolled at `(x, y)`. `delta` is a signed notch count
    /// (positive = up / right); `vertical` selects the axis.
    Wheel {
        x: u16,
        y: u16,
        vertical: bool,
        delta: i16,
    },
    /// Set the remote clipboard contents.
    Clipboard(String),
    /// Request a full framebuffer refresh.
    Refresh,
    /// The viewer's available display area or screen scaling changed; request the target
    /// resize its desktop to match. Backends without dynamic-resize support ignore it.
    Resize(DesktopViewport),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signing_in_is_one_way() {
        let state = LogonState::at_logon_screen();
        assert!(state.still_at_logon_screen());

        let observer = state.clone();
        state.mark_logged_on();
        assert!(!observer.still_at_logon_screen());

        // Nothing can put the session back at the sign-in screen.
        state.mark_logged_on();
        assert!(!observer.still_at_logon_screen());
    }

    #[test]
    fn a_backend_that_cannot_tell_never_suppresses() {
        assert!(!LogonState::logged_on().still_at_logon_screen());
    }

    fn viewport(width: u16, height: u16, scale: u16) -> DesktopViewport {
        DesktopViewport {
            width,
            height,
            scale,
        }
    }

    #[test]
    fn a_browser_viewport_is_sized_in_screen_pixels() {
        assert_eq!(
            DesktopViewport::from_browser(1280, 720, Some(150)),
            viewport(1920, 1080, 150)
        );
        assert_eq!(
            DesktopViewport::from_browser(1920, 1080, None),
            viewport(1920, 1080, 100)
        );
        // Zoomed out: fewer pixels than CSS pixels, and no UI scaling below 100 percent.
        assert_eq!(
            DesktopViewport::from_browser(2000, 1000, Some(80)),
            viewport(1600, 800, 100)
        );
        // An absurd ratio is bounded.
        assert_eq!(
            DesktopViewport::from_browser(400, 300, Some(u16::MAX)),
            viewport(2000, 1500, 500)
        );
    }

    #[test]
    fn a_browser_viewport_too_large_in_screen_pixels_is_left_unscaled() {
        // 6016x3384 is past a frame's size, and 12000 wide past the protocol's.
        assert_eq!(
            DesktopViewport::from_browser(3008, 1692, Some(200)),
            viewport(3008, 1692, 100)
        );
        assert_eq!(
            DesktopViewport::from_browser(6000, 300, Some(200)),
            viewport(6000, 300, 100)
        );
    }

    #[test]
    fn user_facing_reason_is_not_the_error_text() {
        let secret = WarpgateError::from(warpgate_common::SecretError::Backend(
            "permission denied on kv/app#token".into(),
        ));
        let error = DesktopConnectionError::from(secret);
        assert!(error.to_string().contains("kv/app"));
        assert_eq!(error.user_facing_reason(), "Secret backend error");

        let error = DesktopConnectionError::Io(std::io::ErrorKind::ConnectionRefused.into());
        assert_eq!(error.user_facing_reason(), "Target refused the connection");

        let error = DesktopConnectionError::Session(
            anyhow::anyhow!("vault said: kv/app#token").context("reading PDU"),
        );
        assert_eq!(error.user_facing_reason(), "The target session failed");
    }
}
