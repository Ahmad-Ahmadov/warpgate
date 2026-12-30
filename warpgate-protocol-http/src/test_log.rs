//! Collects what a test logs, at every level, so it can assert what a log line
//! says and what it must never say.
//!
//! A test that only asserts an absence passes just as well when nothing was
//! captured: assert the line that should be there first.

use std::fmt::{Debug, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::subscriber::DefaultGuard;
use tracing::{Event, Metadata, Subscriber};

#[derive(Clone, Default)]
pub struct Log {
    lines: Arc<Mutex<String>>,
    spans: Arc<AtomicU64>,
}

impl Log {
    /// Captures on this thread until the guard is dropped, which covers tasks
    /// spawned by a current-thread runtime
    pub fn capture() -> (Self, DefaultGuard) {
        let log = Self::default();
        let guard = tracing::subscriber::set_default(log.clone());
        (log, guard)
    }

    pub fn text(&self) -> String {
        self.lines.lock().unwrap().clone()
    }

    fn push(&self, head: &str, record: impl FnOnce(&mut Fields)) {
        let mut line = Fields(head.to_owned());
        record(&mut line);
        let mut lines = self.lines.lock().unwrap();
        lines.push_str(&line.0);
        lines.push('\n');
    }
}

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        let _ = write!(self.0, " {}={value:?}", field.name());
    }
}

impl Subscriber for Log {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, attrs: &Attributes<'_>) -> Id {
        self.push("span", |line| attrs.record(line));
        Id::from_u64(self.spans.fetch_add(1, Ordering::Relaxed) + 1)
    }

    fn record(&self, _: &Id, _: &Record<'_>) {}

    fn record_follows_from(&self, _: &Id, _: &Id) {}

    fn event(&self, event: &Event<'_>) {
        self.push(event.metadata().level().as_str(), |line| event.record(line));
    }

    fn enter(&self, _: &Id) {}

    fn exit(&self, _: &Id) {}
}
