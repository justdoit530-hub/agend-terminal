//! Isolated holder process: one PTY and one alacritty screen per instance.
//! A client can die and a new one can reconnect; the agent keeps running and
//! the screen is read back from the grid, not from a byte replay.
//!
//! Unix only. On other platforms the crate is an empty shell so a Windows
//! workspace build still succeeds. This POC is not wired into the daemon.

use std::ffi::OsString;
use std::process::ExitCode;

#[cfg(unix)]
mod client;
#[cfg(unix)]
mod exit;
#[cfg(unix)]
mod paths;
#[cfg(unix)]
mod protocol;
#[cfg(unix)]
mod pty;
#[cfg(unix)]
mod screen;
#[cfg(unix)]
mod server;

#[cfg(unix)]
pub use client::HolderClient;
#[cfg(unix)]
pub use paths::{agend_home, lock_holder, read_lock_pid, HolderPaths};
#[cfg(unix)]
pub use protocol::{ProtocolVersion, Request, Response};

#[cfg(unix)]
pub fn run(args: Vec<OsString>) -> ExitCode {
    match boot(args) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("agend-holder-poc: {message}");
            ExitCode::from(2)
        }
    }
}

#[cfg(not(unix))]
pub fn run(_args: Vec<OsString>) -> ExitCode {
    eprintln!("agend-holder-poc: this POC supports unix only");
    ExitCode::from(2)
}

#[cfg(unix)]
use std::fs::{self, File, OpenOptions};
#[cfg(unix)]
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::fd::AsRawFd;
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, FileExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::net::UnixListener;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::time::Duration;

#[cfg(unix)]
fn boot(args: Vec<OsString>) -> Result<ExitCode, String> {
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    let [id] = args.as_slice() else {
        return Err("usage: agend-holder-poc <instance-id>".into());
    };
    paths::validate_instance_id(id)?;
    let home = paths::agend_home()?;
    paths::refuse_production_home(&home)?;
    if !home.is_dir() {
        return Err(format!(
            "AGEND_HOME {} does not exist or is not a directory",
            home.display()
        ));
    }
    let paths = paths::HolderPaths::new(&home, id);
    paths.check_socket_len()?;

    for dir in [home.join("run"), paths.dir.clone()] {
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == ErrorKind::AlreadyExists && dir.is_dir() => {}
            Err(e) => {
                return Err(format!("create {}: {e}", dir.display()));
            }
        }
    }
    fs::set_permissions(&paths.dir, fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod {}: {e}", paths.dir.display()))?;

    let Some(lock) = take_lock(&paths.lock)? else {
        let pid = paths::read_lock_pid(&paths.lock)
            .map(|pid| pid.to_string())
            .unwrap_or_else(|| "?".into());
        eprintln!("holder for {id} already running (pid {pid})");
        return Ok(ExitCode::from(1));
    };
    let record = format!(
        "{:<width$}\n",
        std::process::id(),
        width = paths::LOCK_PID_WIDTH - 1
    );
    lock.write_all_at(record.as_bytes(), 0)
        .and_then(|()| lock.set_len(paths::LOCK_PID_WIDTH as u64))
        .map_err(|e| format!("write {}: {e}", paths.lock.display()))?;

    detach(&paths.log)?;
    eprintln!("started pid {}", std::process::id());

    match fs::remove_file(&paths.socket) {
        Ok(()) => {}
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("remove old {}: {e}", paths.socket.display())),
    }
    let listener = UnixListener::bind(&paths.socket)
        .map_err(|e| format!("bind {}: {e}", paths.socket.display()))?;
    server::serve(listener, home);
    let _ = fs::remove_file(&paths.socket);
    let _ = lock.set_len(0);
    drop(lock);
    let _ = fs::remove_file(&paths.lock);
    eprintln!("stopped");
    Ok(ExitCode::SUCCESS)
}

#[cfg(unix)]
fn take_lock(path: &std::path::Path) -> Result<Option<File>, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("open {}: {e}", path.display()))?;
    let deadline = std::time::Instant::now() + Duration::from_millis(500);
    loop {
        // SAFETY: flock on an fd we own; held until `file` is dropped.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(Some(file));
        }
        let err = io::Error::last_os_error();
        if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
            return Err(format!("lock {}: {err}", path.display()));
        }
        if std::time::Instant::now() >= deadline {
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn detach(log: &Path) -> Result<(), String> {
    use std::os::unix::fs::OpenOptionsExt;
    // SAFETY: setsid and signal on this process only.
    unsafe {
        if libc::setsid() == -1 {
            return Err(format!(
                "setsid: {} (start the holder from another process)",
                io::Error::last_os_error()
            ));
        }
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGQUIT, libc::SIGTERM] {
            libc::signal(signal, libc::SIG_IGN);
        }
    }
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(log)
        .map_err(|e| format!("open {}: {e}", log.display()))?;
    let null = File::open("/dev/null").map_err(|e| format!("open /dev/null: {e}"))?;
    // SAFETY: dup2 onto the standard descriptors from fds we own.
    let ok = unsafe {
        libc::dup2(null.as_raw_fd(), 0) != -1
            && libc::dup2(log_file.as_raw_fd(), 1) != -1
            && libc::dup2(log_file.as_raw_fd(), 2) != -1
    };
    if ok {
        Ok(())
    } else {
        Err(format!("redirect stdio: {}", io::Error::last_os_error()))
    }
}
