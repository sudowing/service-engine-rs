//! The service logger (P-230, P-231). `ignite()` returns it, so consumers
//! log through it too. Records keep Node's events, messages and fields
//! (`resource_call`, `resource_response`, `validation_error`, ...).
//!
//! Two outputs ([`LogFormat`]):
//!
//! - **`tracing` (default):** each record is a `tracing` event with target
//!   `service_engine`, at the matching level (bunyan `fatal` → `ERROR`).
//!   The message is the record's `msg`. `app`, `resource`, `operation` and
//!   `request_id` (from `requestId` or `reqId`) are event fields when the
//!   record has them, and `fields` holds all of the record's fields as JSON.
//!   (tracing field names are fixed per call site, so the record's
//!   arbitrary keys can't each be a field.) The application chooses where
//!   events go by installing a subscriber, as with any Rust library.
//! - **bunyan:** one JSON line per record on stdout, byte-compatible with
//!   the Node package's bunyan 1.8 logger, for log pipelines that parse it.
//!   Keys are in bunyan's order: `name`, `hostname`, `pid`, `level`, the
//!   call's fields (a field that reuses one of those names replaces it in
//!   place), `msg`, `time`, `v: 0`.
//!
//! Node's logger is created with `level: 0`, so every record is written.
//! In tracing mode the subscriber's filter applies as well.

use std::sync::Arc;

use indexmap::IndexMap;
use serde_json::Value;

use crate::value::date_to_iso_string;

/// bunyan levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    /// 10
    Trace = 10,
    /// 20
    Debug = 20,
    /// 30
    Info = 30,
    /// 40
    Warn = 40,
    /// 50
    Error = 50,
    /// 60
    Fatal = 60,
}

impl Level {
    /// bunyan's level names (`resolveLevel`).
    pub fn from_name(name: &str) -> Option<Level> {
        Some(match name.to_ascii_lowercase().as_str() {
            "trace" => Level::Trace,
            "debug" => Level::Debug,
            "info" => Level::Info,
            "warn" => Level::Warn,
            "error" => Level::Error,
            "fatal" => Level::Fatal,
            _ => return None,
        })
    }
}

/// Fields of one record, in insertion order.
pub type Fields = IndexMap<String, Value>;

/// Build [`Fields`] from `(key, value)` pairs.
pub fn fields<const N: usize>(pairs: [(&str, Value); N]) -> Fields {
    pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
}

type LineSink = Arc<dyn Fn(Level, &str) + Send + Sync>;

/// Where [`Logger`] records go (`IgniteOptions::log_format`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    /// `tracing` events (target `service_engine`); see the module docs.
    #[default]
    Tracing,
    /// The Node package's bunyan JSON lines, on stdout.
    Bunyan,
}

#[derive(Clone)]
enum Output {
    Tracing,
    /// a bunyan JSON line per record
    Lines(LineSink),
}

/// The service logger. Clones share their level, like the one bunyan
/// logger Node passes around.
#[derive(Clone)]
pub struct Logger {
    /// the logger name (`name` in every record; `app` in tracing events)
    pub name: String,
    /// records below this level are dropped (Node: `level: 0`, none)
    level: Arc<std::sync::atomic::AtomicI64>,
    hostname: String,
    pid: u32,
    output: Output,
}

/// Emit a record as a `tracing` event at a level known at compile time
/// (tracing's call sites are static), skipping the JSON when disabled.
macro_rules! emit {
    ($level:expr, $name:expr, $fields:expr, $msg:expr) => {
        if tracing::enabled!(target: "service_engine", $level) {
            let text = |key: &str| $fields.get(key).and_then(serde_json::Value::as_str);
            tracing::event!(
                target: "service_engine",
                $level,
                app = %$name,
                resource = text("resource"),
                operation = text("operation"),
                request_id = text("requestId").or_else(|| text("reqId")),
                fields = %serde_json::Value::Object($fields.clone().into_iter().collect()),
                "{}",
                $msg
            );
        }
    };
}

fn emit_tracing(level: Level, name: &str, fields: &Fields, msg: &str) {
    match level {
        Level::Trace => emit!(tracing::Level::TRACE, name, fields, msg),
        Level::Debug => emit!(tracing::Level::DEBUG, name, fields, msg),
        Level::Info => emit!(tracing::Level::INFO, name, fields, msg),
        Level::Warn => emit!(tracing::Level::WARN, name, fields, msg),
        Level::Error | Level::Fatal => emit!(tracing::Level::ERROR, name, fields, msg),
    }
}

impl std::fmt::Debug for Logger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Logger")
            .field("name", &self.name)
            .field("level", &self.level())
            .finish()
    }
}

impl Logger {
    /// `createLogger({ name, level: 0 })`, emitting `tracing` events.
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            level: Arc::new(std::sync::atomic::AtomicI64::new(0)),
            hostname: gethostname::gethostname().to_string_lossy().into_owned(),
            pid: std::process::id(),
            output: Output::Tracing,
        }
    }

    /// A logger with the given output.
    pub fn with_format(name: impl Into<String>, format: LogFormat) -> Self {
        let logger = Self::new(name);
        match format {
            LogFormat::Tracing => logger,
            LogFormat::Bunyan => logger.bunyan(),
        }
    }

    /// The current level (`logger.level()`).
    pub fn level(&self) -> i64 {
        self.level.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// `logger.level(value)`: drop records below `level` on this logger and
    /// every clone of it.
    pub fn set_level(&self, level: i64) {
        self.level
            .store(level, std::sync::atomic::Ordering::Relaxed);
    }

    /// Write bunyan JSON lines to stdout, like the Node package.
    pub fn bunyan(self) -> Self {
        self.with_sink(|line| println!("{line}"))
    }

    /// Send each record's bunyan JSON line to `sink` instead.
    pub fn with_sink(mut self, sink: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.output = Output::Lines(Arc::new(move |_, line| sink(line)));
        self
    }

    /// Emit `tracing` events (the default).
    pub fn tracing(mut self) -> Self {
        self.output = Output::Tracing;
        self
    }

    /// bunyan `mkRecord` as JSON text, with the time given (ms).
    pub fn record(&self, level: Level, fields: &Fields, msg: &str, time_ms: f64) -> String {
        let mut rec = serde_json::Map::new();
        rec.insert("name".into(), Value::from(self.name.clone()));
        rec.insert("hostname".into(), Value::from(self.hostname.clone()));
        rec.insert("pid".into(), Value::from(self.pid));
        rec.insert("level".into(), Value::from(level as i64));
        for (k, v) in fields {
            rec.insert(k.clone(), v.clone());
        }
        rec.insert("msg".into(), Value::from(msg));
        if !rec.contains_key("time") {
            rec.insert(
                "time".into(),
                Value::from(date_to_iso_string(time_ms).unwrap_or_default()),
            );
        }
        rec.insert("v".into(), Value::from(0));
        Value::Object(rec).to_string()
    }

    /// Write one record at `level` (skipped below the logger's level).
    pub fn log(&self, level: Level, fields: Fields, msg: &str) {
        if (level as i64) < self.level() {
            return;
        }
        match &self.output {
            Output::Tracing => emit_tracing(level, &self.name, &fields, msg),
            Output::Lines(sink) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0.0, |d| d.as_millis() as f64);
                sink(level, &self.record(level, &fields, msg, now));
            }
        }
    }

    /// Log at `trace` (`logger.trace(fields, msg)`).
    pub fn trace(&self, fields: Fields, msg: &str) {
        self.log(Level::Trace, fields, msg);
    }
    /// Log at `debug` (`logger.debug(fields, msg)`).
    pub fn debug(&self, fields: Fields, msg: &str) {
        self.log(Level::Debug, fields, msg);
    }
    /// Log at `info` (`logger.info(fields, msg)`).
    pub fn info(&self, fields: Fields, msg: &str) {
        self.log(Level::Info, fields, msg);
    }
    /// Log at `warn` (`logger.warn(fields, msg)`).
    pub fn warn(&self, fields: Fields, msg: &str) {
        self.log(Level::Warn, fields, msg);
    }
    /// Log at `error` (`logger.error(fields, msg)`).
    pub fn error(&self, fields: Fields, msg: &str) {
        self.log(Level::Error, fields, msg);
    }
    /// Log at `fatal` (`logger.fatal(fields, msg)`).
    pub fn fatal(&self, fields: Fields, msg: &str) {
        self.log(Level::Fatal, fields, msg);
    }
}

/// A logger that records `(level, record)` pairs, for tests.
#[derive(Clone, Default)]
pub struct Captured(pub Arc<std::sync::Mutex<Vec<(Level, Value)>>>);

impl Captured {
    /// A logger writing into this capture.
    pub fn logger(&self, name: &str) -> Logger {
        let store = Arc::clone(&self.0);
        let mut logger = Logger::new(name);
        logger.output = Output::Lines(Arc::new(move |level, line| {
            let value = serde_json::from_str(line).unwrap_or(Value::Null);
            store.lock().expect("capture lock").push((level, value));
        }));
        logger
    }

    /// Every captured record.
    pub fn records(&self) -> Vec<(Level, Value)> {
        self.0.lock().expect("capture lock").clone()
    }

    /// The most recent record.
    pub fn last(&self) -> Option<(Level, Value)> {
        self.records().pop()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_follow_bunyans_key_order() {
        let logger = Logger::new("parity-app");
        let line = logger.record(
            Level::Info,
            &fields([
                ("requestId", Value::from("r1")),
                ("pid", Value::from("override")),
            ]),
            "resource_response",
            0.0,
        );
        let v: Value = serde_json::from_str(&line).unwrap();
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "name",
                "hostname",
                "pid",
                "level",
                "requestId",
                "msg",
                "time",
                "v"
            ]
        );
        assert_eq!(v["pid"], "override");
        assert_eq!(v["level"], 30);
        assert_eq!(v["time"], "1970-01-01T00:00:00.000Z");
        assert_eq!(v["v"], 0);
    }

    /// One captured event: its level and fields.
    type CapturedEvent = (tracing::Level, IndexMap<String, String>);

    /// Records every event's level and fields (the message is `message`).
    #[derive(Default, Clone)]
    struct EventCapture(Arc<std::sync::Mutex<Vec<CapturedEvent>>>);

    impl tracing::Subscriber for EventCapture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Visitor<'a>(&'a mut IndexMap<String, String>);
            impl tracing::field::Visit for Visitor<'_> {
                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    self.0.insert(field.name().to_owned(), value.to_owned());
                }
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    self.0.insert(field.name().to_owned(), format!("{value:?}"));
                }
            }
            assert_eq!(event.metadata().target(), "service_engine");
            let mut map = IndexMap::new();
            event.record(&mut Visitor(&mut map));
            self.0
                .lock()
                .unwrap()
                .push((*event.metadata().level(), map));
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }

    #[test]
    fn emits_tracing_events_by_default() {
        let capture = EventCapture::default();
        tracing::subscriber::with_default(capture.clone(), || {
            let logger = Logger::new("parity-app");
            logger.info(
                fields([
                    ("requestId", Value::from("r1")),
                    ("resource", Value::from("public_users")),
                    ("operation", Value::from("read")),
                    ("sql", Value::from("select 1")),
                ]),
                "resource_response",
            );
            logger.fatal(fields([("summary", Value::from("s"))]), "startup_failed");
        });
        let events = capture.0.lock().unwrap().clone();
        assert_eq!(events.len(), 2);

        let (level, event) = &events[0];
        assert_eq!(*level, tracing::Level::INFO);
        assert_eq!(event["message"], "resource_response");
        assert_eq!(event["app"], "parity-app");
        assert_eq!(event["resource"], "public_users");
        assert_eq!(event["operation"], "read");
        assert_eq!(event["request_id"], "r1");
        assert_eq!(
            event["fields"],
            r#"{"requestId":"r1","resource":"public_users","operation":"read","sql":"select 1"}"#
        );

        // bunyan fatal is tracing ERROR; absent fields are not recorded
        let (level, event) = &events[1];
        assert_eq!(*level, tracing::Level::ERROR);
        assert_eq!(event["message"], "startup_failed");
        assert!(!event.contains_key("resource"));
        assert!(!event.contains_key("request_id"));
    }

    #[test]
    fn the_bunyan_format_writes_lines_not_events() {
        let capture = EventCapture::default();
        let lines = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = Arc::clone(&lines);
        tracing::subscriber::with_default(capture.clone(), || {
            let logger = Logger::with_format("x", LogFormat::Bunyan)
                .with_sink(move |line| sink.lock().unwrap().push(line.to_owned()));
            logger.info(fields([]), "hello");
        });
        assert!(capture.0.lock().unwrap().is_empty());
        let line: Value = serde_json::from_str(&lines.lock().unwrap()[0]).unwrap();
        assert_eq!(line["msg"], "hello");
        assert_eq!(line["level"], 30);
    }

    #[test]
    fn captures_records() {
        let capture = Captured::default();
        let logger = capture.logger("x");
        logger.fatal(fields([("summary", Value::from("s"))]), "startup_failed");
        let (level, rec) = capture.last().unwrap();
        assert_eq!(level, Level::Fatal);
        assert_eq!(rec["msg"], "startup_failed");
        assert_eq!(rec["level"], 60);
    }
}
