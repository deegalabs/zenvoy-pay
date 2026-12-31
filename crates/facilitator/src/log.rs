//! Where the log of the command goes: one line for each event of this workspace, at `INFO` and above.
//!
//! Events of other crates are not written: what they put into a line, an address with a key in it for
//! one, is not known here. Whoever adds a crate to the workspace that logs adds it to [`OURS`].

use std::fmt::{self, Write as _};
use std::io::Write;
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tracing::field::{Field, Visit};
use tracing::level_filters::LevelFilter;
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Level, Metadata, Subscriber};

const OURS: [&str; 5] = [
    "bsc_settle",
    "facilitator",
    "merchant_client",
    "pay_core",
    "zcash_watch",
];

/// Writes each line to `W` as a whole. A line that cannot be written is lost, and the service goes on.
pub struct Lines<W>(Mutex<W>);

impl<W: Write + Send + 'static> Lines<W> {
    pub fn new(out: W) -> Self {
        Self(Mutex::new(out))
    }
}

/// Tries to log each panic by its place, without its text. That is of a library as a rule, and what is in it
/// is not known here.
pub fn tell_of_panics() {
    std::panic::set_hook(Box::new(|panic| {
        let place = panic.location().map(|at| (at.file(), at.line()));
        let (file, line) = place.unwrap_or(("unknown", 0));
        // The rest of the path is of the machine that built this.
        let file = file.rsplit('/').next().unwrap_or(file);
        tracing::error!(file, line, "a task panicked");
    }));
}

/// The crate of a target is what is before its first `::`.
fn is_ours(target: &str) -> bool {
    let of = target.split("::").next().unwrap_or(target);
    OURS.contains(&of)
}

impl<W: Write + Send + 'static> Subscriber for Lines<W> {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.is_event() && *metadata.level() <= Level::INFO && is_ours(metadata.target())
    }

    fn max_level_hint(&self) -> Option<LevelFilter> {
        Some(LevelFilter::INFO)
    }

    fn event(&self, event: &Event<'_>) {
        // A clock before 1970 is told elsewhere.
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let now_ms = now.map_or(0, |now| now.as_millis());
        let mut line = Line::default();
        event.record(&mut line);
        let (level, message, fields) = (event.metadata().level(), line.message, line.fields);
        let text = format!("{now_ms} {level} {message}{fields}\n");
        let mut out = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = out.write_all(text.as_bytes()).and_then(|()| out.flush());
    }

    // No span is enabled.
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

#[derive(Default)]
struct Line {
    message: String,
    fields: String,
}

impl Visit for Line {
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        // Writing to a `String` does not fail.
        if field.name() == "message" {
            let _ = write!(OneLine(&mut self.message), "{value:?}");
        } else {
            let _ = write!(self.fields, " {field}=");
            let _ = write!(OneLine(&mut self.fields), "{value:?}");
        }
    }
}

/// Text that stays on its line: what another program said can be in it.
struct OneLine<'a>(&'a mut String);

impl fmt::Write for OneLine<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        for c in text.chars() {
            if c.is_control() {
                self.0.extend(c.escape_default());
            } else {
                self.0.push(c);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[derive(Clone, Default)]
    struct Out(Arc<Mutex<Vec<u8>>>);

    impl Write for Out {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The hook is one of the process, so it is taken away again.
    #[test]
    #[allow(clippy::panic)]
    fn a_panic_is_told_by_its_place_and_not_by_its_text() {
        let out = Out::default();
        tracing::subscriber::with_default(Lines::new(out.clone()), || {
            tell_of_panics();
            let ended = std::panic::catch_unwind(|| panic!("a secret\nERROR a line"));
            drop(std::panic::take_hook());
            assert!(ended.is_err());
        });
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.contains(" ERROR a task panicked file=\"log.rs\" line="));
        assert!(!text.contains("secret"), "{text}");
    }

    #[test]
    fn only_the_events_of_this_workspace_are_written_each_on_one_line() {
        let out = Out::default();
        tracing::subscriber::with_default(Lines::new(out.clone()), || {
            tracing::info!(invoice = 7, reason = "a\nb", "told");
            tracing::error!(target: "zcash_watch::blocks", "of another crate of ours");
            tracing::debug!("too fine");
            tracing::error!(target: "h2::client", "not ours");
            tracing::error!(target: "facilitators", "nor this");
            let _span = tracing::error_span!("a span", secret = "no").entered();
        });
        let text = String::from_utf8(out.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<_> = text
            .lines()
            .map(|line| line.split_once(' ').unwrap().1)
            .collect();
        let expected = [
            "INFO told invoice=7 reason=\"a\\nb\"",
            "ERROR of another crate of ours",
        ];
        assert_eq!(lines, expected);
    }
}
