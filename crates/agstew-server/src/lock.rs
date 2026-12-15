//! One daemon per socket directory: `<socket dir>/daemon.lock`, an exclusive `flock` the daemon
//! holds for its whole life (handed over across `agstew reload`'s in-place `exec`).
//!
//! The lock, not a connect attempt, decides whether a daemon runs: a socket that cannot be
//! reached (a sandbox around the caller, file modes) says nothing about the daemon behind it,
//! while a held lock proves a live process (the kernel releases it when the process dies, even
//! on `SIGKILL`). The file is never deleted: a new file would be a different inode, and a second
//! daemon could lock it while the first still runs.

use anyhow::{anyhow, bail, Context, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::io::{AsRawFd, FromRawFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// File name of the lock, next to the socket.
pub const LOCK_FILE_NAME: &str = "daemon.lock";

/// How long a starting daemon waits for the lock (a stopping predecessor saving its final
/// snapshot, a concurrent start) before it gives up.
pub const LOCK_WAIT: Duration = Duration::from_secs(10);

const RETRY_EVERY: Duration = Duration::from_millis(50);

/// `<socket dir>/daemon.lock`.
pub fn lock_path(socket_path: &Path) -> PathBuf {
    socket_path.parent().unwrap_or_else(|| Path::new("/tmp")).join(LOCK_FILE_NAME)
}

/// What the lock holder wrote into the lock file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LockInfo {
    pub pid: u32,
    pub version: String,
    pub started_at_ms: u64,
    pub socket: String,
}

impl LockInfo {
    pub fn current(socket_path: &Path) -> Self {
        Self {
            pid: std::process::id(),
            version: agstew_proto::build_version().to_string(),
            started_at_ms: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0),
            socket: socket_path.display().to_string(),
        }
    }

    fn render(&self) -> String {
        format!(
            "pid={}\nversion={}\nstarted_at_ms={}\nsocket={}\n",
            self.pid, self.version, self.started_at_ms, self.socket
        )
    }

    fn parse(text: &str) -> Option<Self> {
        let mut info = LockInfo::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            match k {
                "pid" => info.pid = v.trim().parse().ok()?,
                "version" => info.version = v.to_string(),
                "started_at_ms" => info.started_at_ms = v.trim().parse().unwrap_or(0),
                "socket" => info.socket = v.to_string(),
                _ => {}
            }
        }
        (info.pid > 0).then_some(info)
    }

    /// `pid 123, agstew 0.1.8, up 5m`.
    pub fn describe(&self) -> String {
        let mut s = format!("pid {}", self.pid);
        if !self.version.is_empty() {
            s.push_str(&format!(", agstew {}", self.version));
        }
        let now = LockInfo::current(Path::new("")).started_at_ms;
        if self.started_at_ms > 0 && now >= self.started_at_ms {
            s.push_str(&format!(", locked {}s ago", (now - self.started_at_ms) / 1000));
        }
        s
    }
}

/// The holder's details from the lock file (best effort: `None` when unreadable or empty).
pub fn read_lock_info(socket_path: &Path) -> Option<LockInfo> {
    std::fs::read_to_string(lock_path(socket_path)).ok().and_then(|t| LockInfo::parse(&t))
}

fn flock(fd: RawFd, op: libc::c_int) -> std::io::Result<()> {
    loop {
        // SAFETY: plain syscall on a descriptor we own.
        if unsafe { libc::flock(fd, op) } == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

fn would_block(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::WouldBlock || err.raw_os_error() == Some(libc::EWOULDBLOCK)
}

/// `flock` not available on this filesystem (NFS / SMB mounts, some FUSE filesystems).
fn unsupported(err: &std::io::Error) -> bool {
    matches!(err.raw_os_error(), Some(e) if e == libc::ENOTSUP || e == libc::EOPNOTSUPP || e == libc::ENOLCK)
}

fn unsupported_error(path: &Path, err: &std::io::Error) -> anyhow::Error {
    anyhow!(
        "cannot lock {}: {err}. agstew keeps one daemon per socket directory with a file lock \
         (flock), which this filesystem does not support, so no daemon was started. Use a socket \
         on a local disk, e.g. `agstew --socket /tmp/agstew-$USER/agstew.sock`.",
        path.display()
    )
}

fn same_file(file: &File, path: &Path) -> bool {
    match (file.metadata(), std::fs::metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// The daemon's lock, held until [`DaemonLock::release`] or process exit.
#[derive(Debug)]
pub struct DaemonLock {
    file: File,
    path: PathBuf,
}

/// Outcome of [`DaemonLock::acquire`].
#[derive(Debug)]
pub enum Acquire {
    Acquired(DaemonLock),
    /// Another process holds the lock (its details, when the file says).
    Held(Option<LockInfo>),
}

impl DaemonLock {
    /// Take the lock, retrying for up to `wait`; `give_up` is asked between retries (e.g. the
    /// socket is already served: no need to wait any longer). A filesystem without `flock`
    /// is an error, never a lock-less start.
    pub fn acquire(socket_path: &Path, wait: Duration, mut give_up: impl FnMut() -> bool) -> Result<Acquire> {
        let path = lock_path(socket_path);
        let deadline = Instant::now() + wait;
        loop {
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(&path)
                .with_context(|| format!("cannot open the daemon lock {}", path.display()))?;
            match flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) {
                // Someone replaced the file between our open and lock (it is never deleted by
                // agstew): lock the file that is there now.
                Ok(()) if !same_file(&file, &path) => continue,
                Ok(()) => return Ok(Acquire::Acquired(DaemonLock { file, path })),
                Err(err) if would_block(&err) => {
                    if Instant::now() >= deadline || give_up() {
                        return Ok(Acquire::Held(read_lock_info(socket_path)));
                    }
                    std::thread::sleep(RETRY_EVERY);
                }
                Err(err) if unsupported(&err) => return Err(unsupported_error(&path, &err)),
                Err(err) => {
                    return Err(anyhow::Error::from(err).context(format!("cannot lock {}", path.display())))
                }
            }
        }
    }

    /// Take over the lock descriptor `fd` inherited across a live-restart `exec`: it must be
    /// the open lock file of this socket directory, and locking it again must succeed (the
    /// same open file description already holds it). Sets `FD_CLOEXEC` again.
    pub fn adopt(fd: RawFd, socket_path: &Path) -> Result<DaemonLock> {
        let path = lock_path(socket_path);
        // SAFETY: fstat only reads the descriptor's metadata.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if fd < 0 || unsafe { libc::fstat(fd, &mut st) } != 0 {
            bail!("inherited lock descriptor {fd} is not open");
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
            bail!("inherited lock descriptor {fd} is not a regular file");
        }
        let meta = std::fs::metadata(&path).with_context(|| format!("no lock file at {}", path.display()))?;
        if meta.dev() != st.st_dev as u64 || meta.ino() != st.st_ino as u64 {
            bail!("inherited descriptor {fd} is not {}", path.display());
        }
        // SAFETY: the descriptor is open and was handed to this image to own.
        let file = unsafe { File::from_raw_fd(fd) };
        if let Err(err) = flock(fd, libc::LOCK_EX | libc::LOCK_NB) {
            // Not ours after all: leave the descriptor open (closing could drop someone's lock).
            std::mem::forget(file);
            bail!("inherited descriptor {fd} does not hold {}: {err}", path.display());
        }
        agstew_core::pty::set_cloexec(fd, true);
        Ok(DaemonLock { file, path })
    }

    /// Find the lock among this process's open descriptors (inherited across `exec` without
    /// being named in the hand-off, e.g. through an older build in between) and adopt it.
    pub fn adopt_inherited(socket_path: &Path) -> Option<DaemonLock> {
        let meta = std::fs::metadata(lock_path(socket_path)).ok()?;
        let fds: Vec<RawFd> = std::fs::read_dir("/dev/fd")
            .ok()?
            .filter_map(|e| e.ok()?.file_name().to_str()?.parse().ok())
            .filter(|fd| *fd > 2)
            .collect();
        fds.into_iter().find_map(|fd| {
            // SAFETY: fstat only reads metadata; a closed descriptor just fails.
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            let matches = unsafe { libc::fstat(fd, &mut st) } == 0
                && st.st_dev as u64 == meta.dev()
                && st.st_ino as u64 == meta.ino();
            if matches { DaemonLock::adopt(fd, socket_path).ok() } else { None }
        })
    }

    /// Record who holds the lock (`pid`, version, time, socket).
    pub fn write_info(&self, info: &LockInfo) -> std::io::Result<()> {
        use std::os::unix::fs::FileExt;
        let text = info.render();
        self.file.set_len(0)?;
        self.file.write_all_at(text.as_bytes(), 0)?;
        (&self.file).flush()
    }

    /// Still the lock of this socket directory (the file at the lock path is the one locked).
    pub fn still_owned(&self) -> bool {
        same_file(&self.file, &self.path)
    }

    pub fn raw_fd(&self) -> RawFd {
        self.file.as_raw_fd()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Unlock and close.
    pub fn release(self) {
        let _ = flock(self.file.as_raw_fd(), libc::LOCK_UN);
    }
}

/// What a client (`stop`, `daemon status`, auto-start) sees of the lock, without taking it.
#[derive(Debug)]
pub enum LockState {
    /// No daemon holds it (or no lock file yet).
    Free,
    /// A running process holds it.
    Held(Option<LockInfo>),
    /// The lock file cannot be checked (a sandbox around the caller, an unsupported filesystem).
    Unknown(std::io::Error),
}

/// Check the lock with a momentary shared lock (a daemon retrying to start tolerates it).
pub fn lock_state(socket_path: &Path) -> LockState {
    let path = lock_path(socket_path);
    let file = match File::open(&path) {
        Ok(f) => f,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return LockState::Free,
        Err(err) => return LockState::Unknown(err),
    };
    match flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) {
        Ok(()) => {
            let _ = flock(file.as_raw_fd(), libc::LOCK_UN);
            LockState::Free
        }
        Err(err) if would_block(&err) => LockState::Held(read_lock_info(socket_path)),
        Err(err) => LockState::Unknown(err),
    }
}

/// Wait up to `timeout` for the lock to be free; `true` when it is (or cannot be checked and
/// no holder is known: `Unknown` counts as not free).
pub fn wait_lock_free(socket_path: &Path, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if matches!(lock_state(socket_path), LockState::Free) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(RETRY_EVERY);
    }
}

/// Device and inode of the socket file at `path` (not followed), recorded right after `bind` so
/// a daemon only ever removes the socket file it created.
pub fn socket_file_id(path: &Path) -> Option<(u64, u64)> {
    std::fs::symlink_metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// Remove `path` only when it is still the socket file `id` names. Returns whether it did.
pub fn remove_socket_if_ours(path: &Path, id: Option<(u64, u64)>) -> bool {
    match (id, socket_file_id(path)) {
        (Some(ours), Some(now)) if ours == now => std::fs::remove_file(path).is_ok(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("agstew-lock-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn info_round_trips_and_needs_a_pid() {
        let info = LockInfo { pid: 42, version: "0.1.8".into(), started_at_ms: 7, socket: "/x/a b.sock".into() };
        assert_eq!(LockInfo::parse(&info.render()), Some(info));
        assert_eq!(LockInfo::parse("version=1\n"), None);
        assert_eq!(LockInfo::parse(""), None);
    }

    #[test]
    fn one_holder_at_a_time_and_released_on_release() {
        let dir = scratch("excl");
        let sock = dir.join("d.sock");
        assert!(matches!(lock_state(&sock), LockState::Free), "no file yet");
        let Acquire::Acquired(lock) = DaemonLock::acquire(&sock, Duration::ZERO, || false).unwrap() else {
            panic!("first acquire must succeed")
        };
        lock.write_info(&LockInfo::current(&sock)).unwrap();
        assert!(lock.still_owned());
        match DaemonLock::acquire(&sock, Duration::from_millis(200), || false).unwrap() {
            Acquire::Held(Some(info)) => assert_eq!(info.pid, std::process::id()),
            other => panic!("second acquire must see the holder: {other:?}"),
        }
        assert!(matches!(lock_state(&sock), LockState::Held(Some(_))));
        // `give_up` ends the wait early.
        let t = Instant::now();
        assert!(matches!(DaemonLock::acquire(&sock, Duration::from_secs(5), || true).unwrap(), Acquire::Held(_)));
        assert!(t.elapsed() < Duration::from_secs(2));
        lock.release();
        assert!(matches!(lock_state(&sock), LockState::Free));
        assert!(wait_lock_free(&sock, Duration::ZERO));
        assert!(lock_path(&sock).exists(), "the lock file is never deleted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_waiting_acquire_gets_the_lock_once_released() {
        let dir = scratch("wait");
        let sock = dir.join("d.sock");
        let Acquire::Acquired(lock) = DaemonLock::acquire(&sock, Duration::ZERO, || false).unwrap() else { panic!() };
        let s2 = sock.clone();
        let waiter = std::thread::spawn(move || DaemonLock::acquire(&s2, Duration::from_secs(5), || false).unwrap());
        std::thread::sleep(Duration::from_millis(300));
        lock.release();
        assert!(matches!(waiter.join().unwrap(), Acquire::Acquired(_)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_replaced_lock_file_is_no_longer_owned() {
        let dir = scratch("replaced");
        let sock = dir.join("d.sock");
        let Acquire::Acquired(lock) = DaemonLock::acquire(&sock, Duration::ZERO, || false).unwrap() else { panic!() };
        std::fs::remove_file(lock_path(&sock)).unwrap();
        assert!(!lock.still_owned());
        std::fs::write(lock_path(&sock), "").unwrap();
        assert!(!lock.still_owned());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The lock survives an `exec` when its descriptor has CLOEXEC cleared (live restart):
    /// a child process that inherits it keeps it held, and `adopt` accepts it only for the
    /// right file.
    #[test]
    fn inherited_descriptor_keeps_the_lock_across_exec() {
        use std::os::unix::process::CommandExt;
        let dir = scratch("exec");
        let sock = dir.join("d.sock");
        // Forking while another test drops a listener would keep it open in the child for a
        // moment (see `crate::TEST_FORK_GUARD`).
        let _fork_guard = crate::TEST_FORK_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        let Acquire::Acquired(lock) = DaemonLock::acquire(&sock, Duration::ZERO, || false).unwrap() else { panic!() };
        let fd = lock.raw_fd();
        // A child that execs `sleep` with the descriptor inherited (CLOEXEC cleared in the child
        // only), then we drop our own copy: the child alone keeps the lock.
        let mut child = unsafe {
            std::process::Command::new("/bin/sleep")
                .arg("2")
                .pre_exec(move || {
                    let flags = libc::fcntl(fd, libc::F_GETFD);
                    libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
                    Ok(())
                })
                .spawn()
                .unwrap()
        };
        drop(lock); // closes our descriptor without unlocking the shared open file description
        std::thread::sleep(Duration::from_millis(100));
        assert!(matches!(lock_state(&sock), LockState::Held(_)), "the exec'd child still holds the lock");
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(wait_lock_free(&sock, Duration::from_secs(2)), "released when the holder exits");

        // `adopt` takes the right descriptor and rejects any other.
        let Acquire::Acquired(lock) = DaemonLock::acquire(&sock, Duration::ZERO, || false).unwrap() else { panic!() };
        let raw = lock.raw_fd();
        std::mem::forget(lock);
        let adopted = DaemonLock::adopt(raw, &sock).expect("adopt the lock's own descriptor");
        assert!(adopted.still_owned());
        let wrong = std::fs::File::create(dir.join("other")).unwrap();
        assert!(DaemonLock::adopt(wrong.as_raw_fd(), &sock).is_err(), "another file is refused");
        assert!(DaemonLock::adopt(9_999, &sock).is_err(), "a closed descriptor is refused");
        adopted.release();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_socket_file_we_bound_is_removed() {
        let dir = scratch("sockid");
        let sock = dir.join("d.sock");
        let l1 = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        let id = socket_file_id(&sock);
        assert!(id.is_some());
        // Replaced by someone else: never removed.
        std::fs::remove_file(&sock).unwrap();
        let _l2 = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        assert!(!remove_socket_if_ours(&sock, id));
        assert!(sock.exists());
        // Our own: removed.
        let id2 = socket_file_id(&sock);
        assert!(remove_socket_if_ours(&sock, id2));
        assert!(!sock.exists());
        assert!(!remove_socket_if_ours(&sock, id2), "already gone");
        drop(l1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
