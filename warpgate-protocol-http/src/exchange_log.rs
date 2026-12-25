//! What is logged about one proxied request or WebSocket once it is over: how
//! it ended, how long it took and how much went through. The session, user,
//! target and client are on the span each of these was created in.
//!
//! A page loads hundreds of files, so a request that worked is only a debug
//! line. A WebSocket is a connection of its own and is logged when it opens and
//! when it closes.

use std::error::Error;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use poem::Request;
use poem::http::{Method, StatusCode, Uri};
use tokio_tungstenite::tungstenite;
use tracing::{Span, debug, info, warn};
use warpgate_common_http::logging::{log_path, log_request_result};
use warpgate_common_http::upstream::cause_chain;

/// A request to the gateway's own pages and API. Reads and static files are
/// per-request detail; what changes something, is refused or fails stays
/// visible.
pub fn gateway_request(
    method: &Method,
    url: &Uri,
    client_ip: Option<&str>,
    status: StatusCode,
    reason: Option<&str>,
) {
    let path = log_path(url);
    // The UI asks for the sign-in state on every visit: there being none is the
    // normal answer before anyone has started signing in
    let routine = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
        && (status.is_success()
            || status.is_redirection()
            || (status == StatusCode::NOT_FOUND && path.ends_with("/api/auth/state")));
    if routine {
        debug!(
            %method,
            %path,
            %status,
            client_ip = client_ip.unwrap_or("<unknown>"),
            "Request"
        );
    } else if let Some(reason) = reason {
        info!(
            %method,
            %path,
            %status,
            client_ip = client_ip.unwrap_or("<unknown>"),
            reason,
            "Request failed"
        );
    } else {
        log_request_result(method, url, client_ip, status);
    }
}

/// A request whose target has not answered yet. Dropped unfinished, the client
/// went away while waiting, which would otherwise leave nothing in the log.
pub struct Waiting {
    method: Method,
    path: String,
    started: Instant,
    over: bool,
}

impl Waiting {
    pub fn new(req: &Request, started: Instant) -> Self {
        Self {
            method: req.method().clone(),
            path: req.original_uri().path().to_owned(),
            started,
            over: false,
        }
    }

    pub fn over(mut self) {
        self.over = true;
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        if !self.over {
            info!(
                method = %self.method,
                path = %self.path,
                duration_ms = self.started.elapsed().as_millis(),
                "The client gave up before the HTTP target answered"
            );
        }
    }
}

enum ResponseEnd {
    Sent,
    TargetFailed(String),
    SessionClosed,
}

/// Travels with a response body and logs when it is dropped, however that came
/// about.
pub struct ResponseLog {
    span: Span,
    method: Method,
    path: String,
    status: StatusCode,
    started: Instant,
    bytes: u64,
    end: ResponseEnd,
}

impl ResponseLog {
    pub fn new(req: &Request, status: StatusCode, started: Instant) -> Self {
        let log = Self {
            span: Span::current(),
            method: req.method().clone(),
            path: req.original_uri().path().to_owned(),
            status,
            started,
            bytes: 0,
            end: ResponseEnd::Sent,
        };
        // The target's own failure, passed to the client as it is
        if status.is_server_error() {
            warn!(
                method = %log.method,
                path = %log.path,
                status = status.as_u16(),
                stage = "target_response",
                duration_ms = started.elapsed().as_millis(),
                "The HTTP target answered with a server error"
            );
        }
        log
    }

    pub fn add(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_add(bytes as u64);
    }

    pub fn target_failed(&mut self, error: &(dyn Error + 'static)) {
        self.end = ResponseEnd::TargetFailed(cause_chain(error));
    }

    pub fn session_closed(&mut self) {
        self.end = ResponseEnd::SessionClosed;
    }
}

impl Drop for ResponseLog {
    fn drop(&mut self) {
        // The body is sent after the request's handler has returned
        let _entered = self.span.enter();
        let duration_ms = self.started.elapsed().as_millis();
        match &self.end {
            ResponseEnd::Sent => debug!(
                method = %self.method,
                path = %self.path,
                status = self.status.as_u16(),
                duration_ms,
                bytes = self.bytes,
                "HTTP request"
            ),
            ResponseEnd::TargetFailed(error) => warn!(
                method = %self.method,
                path = %self.path,
                status = self.status.as_u16(),
                duration_ms,
                bytes = self.bytes,
                stage = "response_body",
                reason = "The target stopped sending its response",
                %error,
                "HTTP target request failed"
            ),
            ResponseEnd::SessionClosed => info!(
                method = %self.method,
                path = %self.path,
                status = self.status.as_u16(),
                duration_ms,
                bytes = self.bytes,
                reason = "the session was closed",
                "HTTP response cut off"
            ),
        }
    }
}

/// How a WebSocket tunnel came to an end
pub enum TunnelEnd {
    /// One side's messages ran out
    Finished,
    Failed(anyhow::Error),
    SessionClosed,
}

/// What has gone through one WebSocket
#[derive(Default)]
pub struct Tunnel {
    from_client: AtomicU64,
    from_target: AtomicU64,
    closed_by: OnceLock<&'static str>,
}

impl Tunnel {
    pub fn client_sent(&self, message: &tungstenite::Message) {
        self.count(&self.from_client, message, "closed by the client");
    }

    pub fn target_sent(&self, message: &tungstenite::Message) {
        self.count(&self.from_target, message, "closed by the target");
    }

    fn count(&self, total: &AtomicU64, message: &tungstenite::Message, closed: &'static str) {
        total.fetch_add(message.len() as u64, Ordering::Relaxed);
        // The other side answers a close with one of its own: the first counts
        if message.is_close() {
            let _ = self.closed_by.set(closed);
        }
    }

    pub fn log_closed(&self, path: &str, started: Instant, end: TunnelEnd) {
        let duration_ms = started.elapsed().as_millis();
        let bytes_from_client = self.from_client.load(Ordering::Relaxed);
        let bytes_from_target = self.from_target.load(Ordering::Relaxed);
        let reason = match &end {
            TunnelEnd::SessionClosed => "the session was closed",
            TunnelEnd::Failed(error) if !is_hang_up(error) => {
                warn!(
                    %path,
                    duration_ms,
                    bytes_from_client,
                    bytes_from_target,
                    stage = "websocket",
                    reason = "The connection failed",
                    error = %format!("{error:#}"),
                    "WebSocket closed"
                );
                return;
            }
            TunnelEnd::Failed(_) | TunnelEnd::Finished => self
                .closed_by
                .get()
                .copied()
                .unwrap_or("dropped without a closing handshake"),
        };
        info!(
            %path,
            duration_ms,
            bytes_from_client,
            bytes_from_target,
            reason,
            "WebSocket closed"
        );
    }
}

/// A peer that went away without the closing handshake, as browsers do when a
/// tab is closed
fn is_hang_up(error: &anyhow::Error) -> bool {
    use std::io::ErrorKind;

    error.chain().any(|error| {
        let io = error.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
            )
        });
        // The server side of the tunnel reports these as text only
        let message = error.to_string();
        io || message.contains("without closing handshake")
            || message.contains("closed connection")
            || message.contains("Connection closed normally")
            // Both sides closed at once, and one close reply came too late
            || message.contains("Sending after closing is not allowed")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_log::Log;

    fn request(uri: &'static str) -> Request {
        Request::builder()
            .uri(poem::http::Uri::from_static(uri))
            .finish()
    }

    #[test]
    fn only_what_changes_or_fails_on_the_gateway_is_above_debug() {
        for (method, path, status, level) in [
            (
                Method::GET,
                "/@warpgate/api/auth/state",
                StatusCode::NOT_FOUND,
                "DEBUG",
            ),
            (
                Method::GET,
                "/@warpgate/assets/app.js",
                StatusCode::OK,
                "DEBUG",
            ),
            (
                Method::POST,
                "/@warpgate/api/auth/login",
                StatusCode::UNAUTHORIZED,
                "INFO",
            ),
            (
                Method::DELETE,
                "/@warpgate/admin/api/roles/1",
                StatusCode::NO_CONTENT,
                "INFO",
            ),
            (
                Method::GET,
                "/@warpgate/admin/api/roles/1",
                StatusCode::NOT_FOUND,
                "INFO",
            ),
            (
                Method::GET,
                "/@warpgate/api/info",
                StatusCode::INTERNAL_SERVER_ERROR,
                "WARN",
            ),
        ] {
            let (log, _guard) = Log::capture();
            gateway_request(&method, &Uri::from_static(path), None, status, None);

            let logged = log.text();
            assert!(logged.starts_with(level), "{method} {path}: {logged}");
        }
    }

    /// Its text can quote what the client sent
    #[test]
    fn a_rejected_request_is_not_an_error_line() {
        let (log, _guard) = Log::capture();
        warpgate_common_http::logging::log_request_error(
            &Method::GET,
            &Uri::from_static("/x"),
            None,
            &poem::Error::from_status(StatusCode::FORBIDDEN),
        );

        let logged = log.text();
        assert!(logged.starts_with("INFO"), "{logged}");
    }

    #[test]
    fn a_request_that_worked_is_only_a_debug_line() {
        let (log, _guard) = Log::capture();
        let mut response = ResponseLog::new(
            &request("/app.js?token=s3cret"),
            StatusCode::OK,
            Instant::now(),
        );
        response.add(40);
        response.add(2);
        drop(response);

        let logged = log.text();
        assert!(logged.starts_with("DEBUG"), "{logged}");
        assert!(logged.contains("bytes=42"), "{logged}");
        assert!(logged.contains("path=/app.js"), "{logged}");
        assert!(!logged.contains("s3cret"), "{logged}");
    }

    /// The client's own 404s are no fault of Warpgate's; the target's 5xx are
    /// worth a warning
    #[test]
    fn only_a_server_error_from_the_target_is_a_warning() {
        for (status, warns) in [
            (StatusCode::NOT_FOUND, false),
            (StatusCode::INTERNAL_SERVER_ERROR, true),
        ] {
            let (log, _guard) = Log::capture();
            drop(ResponseLog::new(&request("/x"), status, Instant::now()));

            let logged = log.text();
            assert!(logged.contains("status="), "{logged}");
            assert_eq!(logged.contains("WARN"), warns, "{status}: {logged}");
        }
    }

    #[test]
    fn a_response_that_breaks_off_is_reported_with_its_cause() {
        let (log, _guard) = Log::capture();
        let mut response = ResponseLog::new(&request("/big"), StatusCode::OK, Instant::now());
        response.target_failed(&std::io::Error::other("unexpected end of stream"));
        drop(response);

        let logged = log.text();
        assert!(logged.starts_with("WARN"), "{logged}");
        assert!(logged.contains(r#"stage="response_body""#), "{logged}");
        assert!(logged.contains("unexpected end of stream"), "{logged}");
    }

    #[test]
    fn an_abandoned_wait_is_logged_and_a_finished_one_is_not() {
        let (log, _guard) = Log::capture();
        Waiting::new(&request("/slow"), Instant::now()).over();
        assert_eq!(log.text(), "");

        drop(Waiting::new(&request("/slow"), Instant::now()));
        assert!(log.text().contains("The client gave up"), "{}", log.text());
    }

    #[test]
    fn a_closed_websocket_says_who_closed_it_and_what_went_through() {
        let (log, _guard) = Log::capture();
        let tunnel = Tunnel::default();
        tunnel.client_sent(&tungstenite::Message::text("s3cret"));
        tunnel.target_sent(&tungstenite::Message::Close(None));
        tunnel.client_sent(&tungstenite::Message::Close(None));

        tunnel.log_closed("/socket", Instant::now(), TunnelEnd::Finished);

        let logged = log.text();
        assert!(logged.starts_with("INFO"), "{logged}");
        assert!(logged.contains("closed by the target"), "{logged}");
        assert!(logged.contains("bytes_from_client=6"), "{logged}");
        assert!(!logged.contains("s3cret"), "{logged}");
    }

    #[test]
    fn a_browser_hanging_up_is_not_a_fault() {
        for (error, warns) in [
            (
                "WebSocket protocol error: Connection reset without closing handshake",
                false,
            ),
            (
                "WebSocket protocol error: Sending after closing is not allowed",
                false,
            ),
            (
                "Space limit exceeded: Message too long: 70000000 > 67108864",
                true,
            ),
        ] {
            let (log, _guard) = Log::capture();
            let error = anyhow::Error::new(std::io::Error::other(error));

            Tunnel::default().log_closed("/socket", Instant::now(), TunnelEnd::Failed(error));

            let logged = log.text();
            assert!(logged.contains("WebSocket closed"), "{logged}");
            assert_eq!(logged.contains("WARN"), warns, "{logged}");
        }
    }
}
