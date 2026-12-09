use std::backtrace::Backtrace;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB per log file before `.1` rotation

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogFileKind {
    Daemon,
    Tui,
    Crash,
}

impl LogFileKind {
    pub fn filename(&self) -> &'static str {
        match self {
            Self::Daemon => "daemon.log",
            Self::Tui => "tui.log",
            Self::Crash => "crash.log",
        }
    }
}

pub fn logs_dir_from_socket(socket_path: &Path) -> PathBuf {
    let runtime_dir = socket_path.parent().unwrap_or_else(|| Path::new("/tmp"));
    runtime_dir.join("logs")
}

pub fn log_file_path(socket_path: &Path, kind: LogFileKind) -> PathBuf {
    logs_dir_from_socket(socket_path).join(kind.filename())
}

fn format_timestamp_ms() -> String {
    let dur = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = dur.as_secs();
    let millis = dur.subsec_millis();
    format!("{secs}.{millis:03}")
}

fn open_rotated_append(path: &Path) -> std::io::Result<File> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    if let Ok(meta) = fs::metadata(path) {
        if meta.len() >= MAX_LOG_BYTES {
            let rotated = path.with_extension("log.1");
            let _ = fs::rename(path, rotated);
        }
    }
    OpenOptions::new().create(true).append(true).open(path)
}

pub fn open_daemon_stderr_file(socket_path: &Path) -> Option<File> {
    let path = log_file_path(socket_path, LogFileKind::Daemon);
    open_rotated_append(&path).ok()
}

pub fn append_log(socket_path: &Path, kind: LogFileKind, level: &str, message: &str) {
    let path = log_file_path(socket_path, kind);
    let Ok(mut file) = open_rotated_append(&path) else {
        return;
    };
    let ts = format_timestamp_ms();
    let pid = std::process::id();
    let single_line = message.replace('\r', "\\r");
    let _ = writeln!(file, "[{ts}] [pid={pid}] [{level}] {single_line}");
    let _ = file.flush();
}

pub fn read_log_tail(socket_path: &Path, kind: LogFileKind, tail_lines: usize) -> Vec<String> {
    let path = log_file_path(socket_path, kind);
    let Ok(raw) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let all: Vec<&str> = raw.lines().collect();
    let skip = all.len().saturating_sub(tail_lines);
    all.into_iter().skip(skip).map(str::to_string).collect()
}

/// Install a global panic hook that runs an optional terminal-restore callback first,
/// captures a full stack backtrace into `<runtime_dir>/logs/crash.log`, and prints the crash file path.
pub fn install_panic_hook(
    component: &'static str,
    socket_path: PathBuf,
    pre_cleanup: Option<fn()>,
) {
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        if let Some(cleanup) = pre_cleanup {
            cleanup();
        }

        let ts = format_timestamp_ms();
        let pid = std::process::id();
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let location = panic_info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());

        let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };

        // `agstew status | head` closes the pipe early: that is a normal shell idiom, not a
        // crash, so exit quietly like other Unix CLIs instead of writing a crash report.
        if payload.starts_with("failed printing to stdout") && payload.contains("Broken pipe") {
            std::process::exit(0);
        }

        let bt = Backtrace::force_capture();
        let crash_path = log_file_path(&socket_path, LogFileKind::Crash);

        if let Ok(mut f) = open_rotated_append(&crash_path) {
            let _ = writeln!(
                f,
                "=== AGSTEW CRASH REPORT ===\n\
                 timestamp: {ts}\n\
                 component: {component}\n\
                 pid:       {pid}\n\
                 thread:    {thread_name}\n\
                 location:  {location}\n\
                 message:   {payload}\n\
                 backtrace:\n{bt}\n\
                 ===========================\n"
            );
            let _ = f.flush();
        }

        append_log(
            &socket_path,
            if component == "daemon" {
                LogFileKind::Daemon
            } else {
                LogFileKind::Tui
            },
            "PANIC",
            &format!("{component} panicked at {location}: {payload}"),
        );

        let _ = writeln!(
            std::io::stderr(),
            "\nagstew ({component}) encountered an internal panic at {location}: {payload}\nCrash log saved to: {}",
            crash_path.display()
        );
        prev_hook(panic_info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_tails_runtime_logs() {
        let dir = PathBuf::from("/tmp").join(format!("agstew-log-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sock = dir.join("agstew.sock");

        append_log(&sock, LogFileKind::Daemon, "INFO", "daemon started");
        append_log(&sock, LogFileKind::Daemon, "WARN", "rpc warning");
        let lines = read_log_tail(&sock, LogFileKind::Daemon, 10);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("daemon started"));
        assert!(lines[1].contains("rpc warning"));

        let _ = fs::remove_dir_all(&dir);
    }
}
