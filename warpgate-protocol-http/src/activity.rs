//! The record of what a user did on an HTTP target, one line for each request,
//! kept as a session recording so that it can be read while the session is
//! still running. A line says what was asked for and how it went. It never
//! holds a query string, a header or a body.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use poem::Request;
use poem::http::{Method, StatusCode, header};
use serde::Serialize;
use time::OffsetDateTime;
use tokio::sync::mpsc;
use tracing::warn;
use warpgate_common::TargetSessionId;
use warpgate_common_http::ext::is_navigation_request;
use warpgate_core::recordings::{
    Error, NDJsonRecordingWriter, Recorder, RecordingWriterOpener, SessionRecordings,
};
use warpgate_db_entities::Recording::RecordingKind;

use crate::proxy::Redirected;

/// Lines waiting to be written. A page can load hundreds of files at once
const QUEUE_CAPACITY: usize = 4096;

/// The room in that queue which what pages load by themselves cannot take
const RESERVED_FOR_ACTIONS: usize = 512;

/// How often a running record rechecks that recording is still enabled, and one
/// that is not running whether it now is
const RECORDER_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// What is longer is cut, so that one request cannot make a line of any size
const MAX_PATH_CHARS: usize = 2048;
const MAX_METHOD_CHARS: usize = 32;

fn cut(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// What someone auditing a session reads first: a page the user opened, or
/// something they changed. The rest is what pages load by themselves
pub fn is_user_action(req: &Request) -> bool {
    !matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS)
        || is_navigation_request(req)
}

#[derive(Serialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    /// A page the user opened in the browser
    Page,
    /// Anything a page asks for by itself
    Request,
    Websocket,
    /// Not a request: some were left out around here
    Gap,
}

/// One line of the record
#[derive(Serialize, Debug)]
pub struct ActivityItem {
    #[serde(with = "time::serde::rfc3339")]
    pub time: OffsetDateTime,
    pub kind: ActivityKind,
    pub method: String,
    pub path: String,
    /// What the user got
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    pub duration_ms: u64,
    /// The size of the request's body, or of what a WebSocket sent
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sent: Option<u64>,
    pub received: u64,
    /// Where a redirect led
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
    /// Set when that was away from Warpgate, where nothing more is seen
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub left: bool,
    /// How it ended, when that was not simply with the whole answer
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<&'static str>,
    /// On a gap line, how many lines were left out
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missed: Option<u64>,
}

impl ActivityItem {
    /// What a page loads by itself, which gives way first when the queue fills
    fn is_background(&self) -> bool {
        self.kind == ActivityKind::Request
            && matches!(self.method.as_str(), "GET" | "HEAD" | "OPTIONS")
    }

    fn gap(missed: u64) -> Self {
        Self {
            time: OffsetDateTime::now_utc(),
            kind: ActivityKind::Gap,
            method: String::new(),
            path: String::new(),
            status: None,
            duration_ms: 0,
            sent: None,
            received: 0,
            redirect: None,
            left: false,
            note: None,
            missed: Some(missed),
        }
    }
}

struct HttpRecorder {
    writer: NDJsonRecordingWriter,
}

impl Recorder for HttpRecorder {
    fn kind() -> RecordingKind {
        RecordingKind::Http
    }

    async fn new(opener: &RecordingWriterOpener) -> warpgate_core::recordings::Result<Self> {
        Ok(Self {
            writer: opener.open_ndjson_data().await?,
        })
    }
}

#[derive(Serialize, Debug)]
#[serde(tag = "type")]
enum Metadata {
    #[serde(rename = "http")]
    Activity,
}

/// One target session's record on this node. Cloned into whatever still has a
/// line to add; the recording ends when the last clone is dropped
#[derive(Clone)]
pub struct ActivityLog {
    sender: mpsc::Sender<ActivityItem>,
    /// Lines left out since the record last said so
    missed: Arc<AtomicU64>,
}

impl ActivityLog {
    pub fn new(recordings: Arc<SessionRecordings>, id: TargetSessionId) -> Self {
        let (sender, receiver) = mpsc::channel(QUEUE_CAPACITY);
        let missed = Arc::<AtomicU64>::default();
        tokio::spawn(write_activity(recordings, id, receiver, missed.clone()));
        Self { sender, missed }
    }

    /// A record that is read back instead of being stored
    #[cfg(test)]
    pub fn captured() -> (Self, mpsc::Receiver<ActivityItem>) {
        let (sender, receiver) = mpsc::channel(QUEUE_CAPACITY);
        let missed = Arc::default();
        (Self { sender, missed }, receiver)
    }

    fn add(&self, item: ActivityItem) {
        let crowded = item.is_background() && self.sender.capacity() <= RESERVED_FOR_ACTIONS;
        if (crowded || self.sender.try_send(item).is_err())
            // Said once for each run of them, not once for each
            && self.missed.fetch_add(1, Ordering::Relaxed) == 0
        {
            warn!("HTTP requests are being left out of the session's record, which cannot keep up");
        }
    }
}

async fn write_activity(
    recordings: Arc<SessionRecordings>,
    id: TargetSessionId,
    mut receiver: mpsc::Receiver<ActivityItem>,
    missed: Arc<AtomicU64>,
) {
    let mut recorder: Option<HttpRecorder> = None;
    let mut checked: Option<Instant> = None;
    while let Some(item) = receiver.recv().await {
        if checked.is_none_or(|at| at.elapsed() >= RECORDER_CHECK_INTERVAL) {
            checked = Some(Instant::now());
            recorder = match recorder.take() {
                // A failed read does not stop the recording
                Some(current) => recordings
                    .enabled()
                    .await
                    .unwrap_or(true)
                    .then_some(current),
                None => recordings
                    .start::<HttpRecorder, _>(&id, Metadata::Activity)
                    .await
                    .inspect_err(|error| {
                        warn!(%id, %error, "Failed to start recording HTTP activity");
                    })
                    .ok()
                    .flatten(),
            };
        }
        let Some(current) = &recorder else {
            continue;
        };
        // Lines are only left out while the queue is full, so once it has
        // drained, all that came before the omission is written
        let lost = if receiver.is_empty() {
            missed.swap(0, Ordering::Relaxed)
        } else {
            0
        };
        let gap = (lost > 0).then(|| ActivityItem::gap(lost));
        let mut closed = false;
        for line in std::iter::once(item).chain(gap) {
            if let Err(error) = current.writer.write_json_line(&line).await {
                warn!(%id, %error, "Failed to record HTTP activity");
                closed |= matches!(error, Error::Closed);
            }
        }
        // A closed writer cannot be reopened: the next line starts anew
        if closed {
            recorder = None;
            checked = None;
        }
    }
}

/// A request on its way to becoming a line. The line is written when this is
/// dropped, so there is one however the request ends
pub struct PendingLine {
    log: ActivityLog,
    /// `None` once written
    item: Option<ActivityItem>,
    started: Instant,
}

impl PendingLine {
    pub fn new(log: &ActivityLog, req: &Request, started: Instant) -> Self {
        let kind = if is_navigation_request(req) {
            ActivityKind::Page
        } else {
            ActivityKind::Request
        };
        Self::of_kind(log, req, started, kind)
    }

    pub fn websocket(log: &ActivityLog, req: &Request, started: Instant) -> Self {
        Self::of_kind(log, req, started, ActivityKind::Websocket)
    }

    fn of_kind(log: &ActivityLog, req: &Request, started: Instant, kind: ActivityKind) -> Self {
        Self {
            log: log.clone(),
            started,
            item: Some(ActivityItem {
                time: OffsetDateTime::now_utc(),
                kind,
                method: cut(req.method().as_str(), MAX_METHOD_CHARS),
                path: cut(req.original_uri().path(), MAX_PATH_CHARS),
                status: None,
                duration_ms: 0,
                sent: req
                    .headers()
                    .get(header::CONTENT_LENGTH)
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.parse::<u64>().ok())
                    .filter(|size| *size > 0),
                received: 0,
                redirect: None,
                left: false,
                note: None,
                missed: None,
            }),
        }
    }

    pub fn answered(&mut self, status: StatusCode) {
        if let Some(item) = &mut self.item {
            item.status = Some(status.as_u16());
        }
    }

    /// The user got an error instead of the target's answer
    pub fn failed(&mut self, status: StatusCode, note: &'static str) {
        self.answered(status);
        self.ended(note);
    }

    pub fn ended(&mut self, note: &'static str) {
        if let Some(item) = &mut self.item {
            item.note = Some(note);
        }
    }

    pub fn redirected(&mut self, redirect: Redirected) {
        if let Some(item) = &mut self.item {
            let (destination, left) = match redirect {
                Redirected::Within(path) => (path, false),
                Redirected::Away(origin) => (origin, true),
            };
            item.redirect = Some(cut(&destination, MAX_PATH_CHARS));
            item.left = left;
        }
    }

    pub fn received(&mut self, bytes: u64) {
        if let Some(item) = &mut self.item {
            item.received = bytes;
        }
    }

    /// A WebSocket's second line, dated when it closed
    pub fn closed(&mut self, note: &'static str, sent: u64, received: u64) {
        if let Some(item) = &mut self.item {
            item.time = OffsetDateTime::now_utc();
            item.sent = Some(sent);
            item.received = received;
            item.note = Some(note);
        }
    }
}

impl Drop for PendingLine {
    fn drop(&mut self) {
        let Some(mut item) = self.item.take() else {
            return;
        };
        item.duration_ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        // Mostly a client that stopped waiting
        if item.status.is_none() && item.note.is_none() {
            item.note = Some("ended before an answer");
        }
        self.log.add(item);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn request(method: Method, uri: &'static str, headers: &[(&str, &str)]) -> Request {
        let mut builder = Request::builder()
            .method(method)
            .uri(poem::http::Uri::from_static(uri));
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        builder.finish()
    }

    #[tokio::test]
    async fn a_request_becomes_one_line_without_its_query_or_headers() {
        let (log, mut lines) = ActivityLog::captured();
        let req = request(
            Method::POST,
            "/app/users?token=s3cret",
            &[("content-length", "12"), ("cookie", "id=s3cret")],
        );

        let mut line = PendingLine::new(&log, &req, Instant::now());
        line.answered(StatusCode::SEE_OTHER);
        line.redirected(Redirected::Away("https://elsewhere.example".into()));
        line.received(40);
        assert!(
            lines.try_recv().is_err(),
            "written before the request was over"
        );
        drop(line);

        let written = serde_json::to_value(lines.try_recv().unwrap()).unwrap();
        assert!(!written.to_string().contains("s3cret"), "{written}");
        assert_eq!(written["kind"], "request");
        assert_eq!(written["method"], "POST");
        assert_eq!(written["path"], "/app/users");
        assert_eq!(written["status"], 303);
        assert_eq!(written["sent"], 12);
        assert_eq!(written["received"], 40);
        assert_eq!(written["redirect"], "https://elsewhere.example");
        assert_eq!(written["left"], json!(true));
        assert!(written.get("note").is_none(), "{written}");
        assert!(lines.try_recv().is_err(), "more than one line");
    }

    #[tokio::test]
    async fn a_request_given_up_on_still_has_its_line() {
        let (log, mut lines) = ActivityLog::captured();
        let req = request(Method::GET, "/slow", &[("accept", "text/html")]);

        drop(PendingLine::new(&log, &req, Instant::now()));

        let line = lines.try_recv().unwrap();
        assert_eq!(line.kind, ActivityKind::Page);
        assert_eq!(line.status, None);
        assert_eq!(line.note, Some("ended before an answer"));
    }

    #[test]
    fn a_line_stays_small_however_long_the_request_or_the_redirect() {
        let (log, mut lines) = ActivityLog::captured();
        let long = "a".repeat(10_000);
        let req = Request::builder()
            .method(Method::from_bytes(long.as_bytes()).unwrap())
            .uri(poem::http::Uri::from_static("/x"))
            .finish();

        let mut line = PendingLine::new(&log, &req, Instant::now());
        line.redirected(Redirected::Away(long));
        drop(line);

        let line = lines.try_recv().unwrap();
        assert_eq!(line.method.len(), MAX_METHOD_CHARS);
        assert_eq!(line.redirect.unwrap().len(), MAX_PATH_CHARS);
    }

    #[test]
    fn what_pages_load_by_themselves_cannot_push_out_what_the_user_did() {
        let (log, mut lines) = ActivityLog::captured();
        let background = request(Method::GET, "/asset", &[]);
        for _ in 0..QUEUE_CAPACITY {
            drop(PendingLine::new(&log, &background, Instant::now()));
        }
        let change = request(Method::POST, "/users", &[]);
        drop(PendingLine::new(&log, &change, Instant::now()));

        assert_eq!(
            log.missed.load(Ordering::Relaxed),
            u64::try_from(RESERVED_FOR_ACTIONS).unwrap()
        );
        let mut kept = Vec::new();
        while let Ok(line) = lines.try_recv() {
            kept.push(line.method);
        }
        assert_eq!(kept.len(), QUEUE_CAPACITY - RESERVED_FOR_ACTIONS + 1);
        assert_eq!(kept.last().map(String::as_str), Some("POST"));
    }

    #[test]
    fn pages_and_changes_are_what_a_user_did() {
        for (method, headers, acted) in [
            (Method::GET, &[("accept", "text/html")][..], true),
            (
                Method::GET,
                &[("accept", "text/html"), ("sec-fetch-mode", "cors")][..],
                false,
            ),
            (Method::GET, &[("accept", "application/json")][..], false),
            (Method::HEAD, &[][..], false),
            (Method::POST, &[][..], true),
            (Method::DELETE, &[][..], true),
        ] {
            let req = request(method.clone(), "/x", headers);
            assert_eq!(is_user_action(&req), acted, "{method} {headers:?}");
        }
    }
}
