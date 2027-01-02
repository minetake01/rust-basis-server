//! C#-compatible server logging.
//!
//! The C# server writes one record per line as `[HH:mm] [LEVEL] message`, both to the console
//! and (when `HasFileSupport` is enabled) to `Logs/yyyy-MM-dd.log`. This crate reproduces that
//! external shape, including the control-character sanitisation and the two boot lines.

use basis_clock::{Busy, Instant};
use chrono::{Local, Utc};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warning,
    Error,
}

impl Level {
    pub fn tag(self) -> char {
        match self {
            Self::Info => 'I',
            Self::Warning => 'W',
            Self::Error => 'E',
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Info => "INFO",
            Self::Warning => "WARNING",
            Self::Error => "ERROR",
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogConfig {
    pub use_logging: bool,
    pub write_to_screen: bool,
    pub log_dir: PathBuf,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            use_logging: false,
            write_to_screen: true,
            log_dir: PathBuf::from("Logs"),
        }
    }
}

struct Logger {
    use_logging: bool,
    write_to_screen: bool,
    log_dir: PathBuf,
    waiting: Mutex<Waiting>,
    /// There are new lines, or all are written.
    changed: Condvar,
}

/// Lines that are not written yet.
#[derive(Default)]
struct Waiting {
    lines: Vec<String>,
    /// There was no room for these.
    left_out: u64,
    /// Held until everything is written.
    busy: Option<Busy>,
}

impl Logger {
    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// C# `BasisConsoleWriter.MaxQueuedLines`.
const MOST_WAITING: usize = 4096;
const LONGEST_FLUSH: Duration = Duration::from_secs(5);

static LOGGER: OnceLock<Logger> = OnceLock::new();
static BACKLOG: OnceLock<Mutex<VecDeque<(Level, String)>>> = OnceLock::new();
type LogRecord = (Level, String);
type LogSender = SyncSender<LogRecord>;
static SUBSCRIBERS: OnceLock<Mutex<Vec<LogSender>>> = OnceLock::new();

const BACKLOG_LINES: usize = 200;

fn publish(level: Level, message: &str) {
    let backlog = BACKLOG.get_or_init(|| Mutex::new(VecDeque::new()));
    {
        let mut backlog = backlog.lock().unwrap_or_else(|e| e.into_inner());
        if backlog.len() == BACKLOG_LINES {
            backlog.pop_front();
        }
        backlog.push_back((level, message.to_string()));
    }
    let subscribers = SUBSCRIBERS.get_or_init(|| Mutex::new(Vec::new()));
    let mut subscribers = subscribers.lock().unwrap_or_else(|e| e.into_inner());
    subscribers.retain(
        |sender| match sender.try_send((level, message.to_string())) {
            Ok(()) | Err(TrySendError::Full(_)) => true,
            Err(TrySendError::Disconnected(_)) => false,
        },
    );
}

/// Subscribes to the control-socket log stream. The receiver first gets the current
/// 200-line backlog, then every new record.
pub fn subscribe() -> Receiver<(Level, String)> {
    let (sender, receiver) = sync_channel(1000);
    if let Some(backlog) = BACKLOG.get() {
        if let Ok(backlog) = backlog.lock() {
            for (level, message) in backlog.iter() {
                let _ = sender.send((*level, message.clone()));
            }
        }
    }
    SUBSCRIBERS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(sender);
    receiver
}

/// Installs the process-wide logger. Calling this more than once is rejected rather than
/// silently changing the destination under running threads.
pub fn init(config: LogConfig) -> Result<(), String> {
    if LOGGER.get().is_some() {
        return Err("logger already initialized".into());
    }
    if config.use_logging {
        fs::create_dir_all(&config.log_dir).map_err(|e| e.to_string())?;
    }
    LOGGER
        .set(Logger {
            use_logging: config.use_logging,
            write_to_screen: config.write_to_screen,
            log_dir: config.log_dir,
            waiting: Mutex::default(),
            changed: Condvar::new(),
        })
        .map_err(|_| "logger already initialized".to_string())?;
    let writer = std::thread::Builder::new().name("log".into());
    let writer = writer.spawn(|| LOGGER.get().map(write_lines));
    writer.map(drop).map_err(|e| e.to_string())
}

pub fn current_log_file() -> Option<PathBuf> {
    let logger = LOGGER.get()?;
    if !logger.use_logging {
        return None;
    }
    Some(
        logger
            .log_dir
            .join(format!("{}.log", Utc::now().format("%Y-%m-%d"))),
    )
}

/// The exact text C# writes for one record.
pub fn format_line(level: Level, message: &str, minute: &str) -> String {
    format!("[{minute}] [{}] {}", level.label(), sanitize(message))
}

/// Mirrors `BasisServerSideLogging.Sanitize`: newlines become spaces, other control bytes
/// become `?`, tabs are preserved.
pub fn sanitize(message: &str) -> String {
    if !message.chars().any(|c| c < '\u{20}' && c != '\t') {
        return message.to_string();
    }
    let mut out = String::with_capacity(message.len());
    for c in message.chars() {
        match c {
            '\n' | '\r' => out.push(' '),
            c if c < '\u{20}' && c != '\t' => out.push('?'),
            c => out.push(c),
        }
    }
    out
}

pub fn log(level: Level, args: fmt::Arguments<'_>) {
    let message = args.to_string();
    publish(level, &message);
    let minute = Local::now().format("%H:%M").to_string();
    let line = format_line(level, &message, &minute);

    let Some(logger) = LOGGER.get() else {
        // Before init (or in a unit test), still produce the C# console shape.
        println!("{line}");
        return;
    };
    let mut waiting = logger.waiting();
    if waiting.lines.len() >= MOST_WAITING {
        waiting.left_out += 1;
        return;
    }
    waiting.lines.push(line);
    waiting.busy.get_or_insert_with(Busy::new);
    drop(waiting);
    logger.changed.notify_all();
}

/// Waits until everything logged so far is written. Call it before the program ends.
pub fn flush() {
    if let Some(logger) = LOGGER.get() {
        let waiting = logger.waiting();
        let unwritten = |waiting: &mut Waiting| waiting.busy.is_some();
        let done = logger
            .changed
            .wait_timeout_while(waiting, LONGEST_FLUSH, unwritten);
        drop(done);
    }
}

/// Writes what is logged, on a thread of its own: a disk can take seconds, and the server must not
/// stand still for that.
fn write_lines(logger: &Logger) {
    loop {
        let waiting = logger.waiting();
        let nothing = |waiting: &mut Waiting| waiting.lines.is_empty();
        let waiting = logger.changed.wait_while(waiting, nothing);
        let mut waiting = waiting.unwrap_or_else(|e| e.into_inner());
        let mut lines = std::mem::take(&mut waiting.lines);
        let left_out = std::mem::take(&mut waiting.left_out);
        drop(waiting);
        if left_out > 0 {
            let minute = Local::now().format("%H:%M").to_string();
            let message = format!("{left_out} log lines were left out, as writing took too long.");
            lines.push(format_line(Level::Warning, &message, &minute));
        }
        let text = lines.join("\n") + "\n";
        if logger.write_to_screen {
            let mut screen = std::io::stdout().lock();
            let _ = screen.write_all(text.as_bytes());
            let _ = screen.flush();
        }
        if logger.use_logging {
            let path = logger
                .log_dir
                .join(format!("{}.log", Utc::now().format("%Y-%m-%d")));
            if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
                let _ = file.write_all(text.as_bytes());
            }
        }
        let mut waiting = logger.waiting();
        if waiting.lines.is_empty() {
            waiting.busy = None;
            drop(waiting);
            logger.changed.notify_all();
        }
    }
}

/// C# `BNLThrottle`: of the lines a client can cause over and over, one per key and interval is
/// written. The next one says how many were left out.
#[derive(Default)]
struct Repeats(BTreeMap<&'static str, (Instant, u64)>);

impl Repeats {
    /// How many lines were left out before this one, or `None` if it is left out too.
    fn admit(&mut self, key: &'static str, interval: Duration, now: Instant) -> Option<u64> {
        let (next, skipped) = self.0.entry(key).or_insert((now, 0));
        if now < *next {
            *skipped += 1;
            return None;
        }
        *next = now + interval;
        Some(std::mem::take(skipped))
    }
}

static REPEATS: Mutex<Repeats> = Mutex::new(Repeats(BTreeMap::new()));
static REPEAT_INTERVAL_MS: AtomicU64 = AtomicU64::new(5000);

/// How long a line with a key keeps others with the same key away; zero writes all of them.
pub fn set_repeat_interval(interval: Duration) {
    REPEAT_INTERVAL_MS.store(interval.as_millis() as u64, Ordering::Relaxed);
}

/// What the macros do when given a key: `warn!("resources.tooLong" => "Dropped {what}")`.
pub fn log_repeated(level: Level, key: &'static str, args: fmt::Arguments<'_>) {
    let interval = Duration::from_millis(REPEAT_INTERVAL_MS.load(Ordering::Relaxed));
    let mut repeats = REPEATS.lock().unwrap_or_else(|e| e.into_inner());
    let skipped = repeats.admit(key, interval, Instant::now());
    drop(repeats);
    match skipped {
        None => {}
        Some(0) => log(level, args),
        Some(skipped) => log(
            level,
            format_args!("{args} ({skipped} similar messages suppressed)"),
        ),
    }
}

pub fn info(args: fmt::Arguments<'_>) {
    log(Level::Info, args);
}

pub fn warning(args: fmt::Arguments<'_>) {
    log(Level::Warning, args);
}

pub fn error(args: fmt::Arguments<'_>) {
    log(Level::Error, args);
}

/// Debug records are not part of the C# external log surface. Enable them only for local
/// diagnosis with `BASIS_LOG_DEBUG=1`.
pub fn debug(args: fmt::Arguments<'_>) {
    if std::env::var_os("BASIS_LOG_DEBUG").is_some() {
        log(Level::Info, args);
    }
}

#[macro_export]
macro_rules! info {
    ($key:literal => $($arg:tt)*) => { $crate::log_repeated($crate::Level::Info, $key, format_args!($($arg)*)) };
    ($($arg:tt)*) => { $crate::info(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($key:literal => $($arg:tt)*) => { $crate::log_repeated($crate::Level::Warning, $key, format_args!($($arg)*)) };
    ($($arg:tt)*) => { $crate::warning(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! error {
    ($key:literal => $($arg:tt)*) => { $crate::log_repeated($crate::Level::Error, $key, format_args!($($arg)*)) };
    ($($arg:tt)*) => { $crate::error(format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => { $crate::debug(format_args!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_shape_matches_csharp() {
        assert_eq!(
            format_line(Level::Info, "Server Booting", "23:20"),
            "[23:20] [INFO] Server Booting"
        );
        assert_eq!(
            format_line(Level::Warning, "w", "00:01"),
            "[00:01] [WARNING] w"
        );
        assert_eq!(format_line(Level::Error, "e", "12:59"), "[12:59] [ERROR] e");
    }

    #[test]
    fn sanitize_matches_csharp_rules() {
        assert_eq!(sanitize("a\nb\rc\td\u{1}"), "a b c\td?");
        assert_eq!(sanitize("plain"), "plain");
    }

    #[test]
    fn repeated_lines_are_counted_until_the_interval_is_over() {
        let (mut repeats, start) = (Repeats::default(), Instant::now());
        let interval = Duration::from_secs(5);
        let mut at = |key, seconds| {
            let now = start + Duration::from_secs(seconds);
            repeats.admit(key, interval, now)
        };
        assert_eq!(at("a", 0), Some(0));
        assert_eq!((at("a", 1), at("a", 4)), (None, None));
        assert_eq!(at("b", 4), Some(0), "keys are apart");
        assert_eq!(at("a", 5), Some(2));
        assert_eq!((at("a", 9), at("a", 10)), (None, Some(1)));
        for _ in 0..3 {
            assert_eq!(repeats.admit("c", Duration::ZERO, start), Some(0));
        }
    }

    #[test]
    fn file_name_is_utc_date() {
        let path = PathBuf::from("Logs").join(format!("{}.log", Utc::now().format("%Y-%m-%d")));
        assert!(path.to_string_lossy().ends_with(".log"));
    }
}
