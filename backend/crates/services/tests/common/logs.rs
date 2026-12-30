//! What the code under test logs, at every level and with every field: each
//! event and each span is written down as text. Written here because
//! `services` has no `tracing-subscriber`; the API's tests have their own, in
//! `test_support.rs`.
//!
//! One subscriber for the whole test binary, which keeps only what a capturing
//! thread logs. A subscriber set for one thread alone would miss lines:
//! `tracing` remembers, per call site and for every thread, that nobody
//! listened when the first one came by.
//!
//! The test's own tasks run on its thread under a current-thread runtime,
//! which `#[tokio::test]` is by default.
//!
//! Included with `#[path]` by the tests that use it; see `scratch.rs`.

use std::cell::RefCell;
use std::fmt::{Debug, Write};
use std::sync::Once;
use std::sync::atomic::{AtomicU64, Ordering};

use tracing::field::{Field, Visit};
use tracing::span;
use tracing::subscriber::Interest;
use tracing::{Event, Metadata, Subscriber};

thread_local! {
    /// What this thread logged since it captures; `None` when it does not.
    static WRITTEN: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// The logs this thread writes while it lives.
pub struct Logs(());

impl Logs {
    pub fn capture() -> Self {
        static INSTALLED: Once = Once::new();
        INSTALLED.call_once(|| {
            tracing::subscriber::set_global_default(Recorder(AtomicU64::new(1)))
                .expect("the test binary has no other subscriber");
        });
        WRITTEN.set(Some(String::new()));
        Self(())
    }

    pub fn text(&self) -> String {
        WRITTEN.with_borrow(|written| written.clone().expect("this thread captures"))
    }
}

impl Drop for Logs {
    fn drop(&mut self) {
        WRITTEN.set(None);
    }
}

struct Line(String);

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn Debug) {
        write!(self.0, " {field}={value:?}").expect("a string takes every write");
    }
}

fn write(record: impl FnOnce(&mut Line)) {
    // Rendered before the buffer is borrowed: a `Debug` may log.
    let mut line = Line(String::new());
    record(&mut line);
    WRITTEN.with_borrow_mut(|written| {
        if let Some(written) = written {
            written.push_str(&line.0);
            written.push('\n');
        }
    });
}

/// Holds the id of the next span.
struct Recorder(AtomicU64);

impl Subscriber for Recorder {
    /// Asked every time rather than once per call site, since the answer
    /// depends on the thread.
    fn register_callsite(&self, _: &'static Metadata<'static>) -> Interest {
        Interest::sometimes()
    }

    fn enabled(&self, _: &Metadata<'_>) -> bool {
        WRITTEN.with_borrow(Option::is_some)
    }

    fn new_span(&self, span: &span::Attributes<'_>) -> span::Id {
        write(|line| span.record(line));
        span::Id::from_u64(self.0.fetch_add(1, Ordering::Relaxed))
    }

    fn record(&self, _: &span::Id, values: &span::Record<'_>) {
        write(|line| values.record(line));
    }

    fn event(&self, event: &Event<'_>) {
        write(|line| event.record(line));
    }

    fn record_follows_from(&self, _: &span::Id, _: &span::Id) {}
    fn enter(&self, _: &span::Id) {}
    fn exit(&self, _: &span::Id) {}
}
