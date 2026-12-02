//! `$AGEND_HOME/run/holders/<id>.{sock,lock,log}` and the production-home guard.
//!
//! Adapted from suzuke/AgEnD crates/agend-holder/src/paths.rs (Apache-2.0).
//! A live holder is judged by the lock file's flock only. Never connect to
//! the socket to probe it: a new connection takes over the current client.

use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

/// macOS `sun_path` holds 104 bytes. Stay under that, including the NUL.
pub const MAX_SOCKET_PATH: usize = 100;
pub const MAX_INSTANCE_ID: usize = 32;
pub const LOCK_PID_WIDTH: usize = 11;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HolderPaths {
    pub dir: PathBuf,
    pub socket: PathBuf,
    pub lock: PathBuf,
    pub log: PathBuf,
}

impl HolderPaths {
    pub fn new(agend_home: &Path, instance_id: &str) -> Self {
        let dir = agend_home.join("run").join("holders");
        Self {
            socket: dir.join(format!("{instance_id}.sock")),
            lock: dir.join(format!("{instance_id}.lock")),
            log: dir.join(format!("{instance_id}.log")),
            dir,
        }
    }

    pub fn check_socket_len(&self) -> Result<(), String> {
        let len = self.socket.as_os_str().len();
        if len > MAX_SOCKET_PATH {
            return Err(format!(
                "socket path is {len} bytes, over the {MAX_SOCKET_PATH}-byte limit: {}",
                self.socket.display()
            ));
        }
        Ok(())
    }
}

/// `AGEND_HOME` must be set and absolute. Existence is checked by the caller
/// after the production-home refusal, so a missing fake `~/.agend` still
/// refuses instead of failing as "not found".
pub fn agend_home() -> Result<PathBuf, String> {
    match std::env::var_os("AGEND_HOME") {
        Some(home) if Path::new(&home).is_absolute() => Ok(PathBuf::from(home)),
        Some(home) => Err(format!(
            "AGEND_HOME must be an absolute path, got {}",
            Path::new(&home).display()
        )),
        None => Err("AGEND_HOME is not set".into()),
    }
}

/// Exit 2 when `AGEND_HOME` is `~/.agend`, `~/.agend-terminal`, or inside either.
/// `~` is the process `HOME` (tests pass a fake one). This does not create or
/// open those directories.
pub fn refuse_production_home(agend_home: &Path) -> Result<(), String> {
    let Some(home) = std::env::var_os("HOME") else {
        return Err("HOME is not set".into());
    };
    let home = PathBuf::from(home);
    for name in [".agend", ".agend-terminal"] {
        let banned = home.join(name);
        if path_is_or_under(agend_home, &banned) {
            return Err(format!(
                "refusing AGEND_HOME {} because it is {} or inside it",
                agend_home.display(),
                banned.display()
            ));
        }
        if let Ok(canon_home) = agend_home.canonicalize() {
            let canon_banned = banned.canonicalize().unwrap_or(banned.clone());
            if path_is_or_under(&canon_home, &canon_banned) {
                return Err(format!(
                    "refusing AGEND_HOME {} because it resolves inside {}",
                    canon_home.display(),
                    canon_banned.display()
                ));
            }
        }
    }
    Ok(())
}

fn path_is_or_under(path: &Path, banned: &Path) -> bool {
    path == banned || path.starts_with(banned)
}

pub fn validate_instance_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= MAX_INSTANCE_ID
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid instance id {id:?}: use 1-{MAX_INSTANCE_ID} characters from A-Z a-z 0-9 _ -, not starting with -"
        ))
    }
}

pub fn read_lock_pid(lock: &Path) -> Option<u32> {
    let mut text = String::new();
    File::open(lock).ok()?.read_to_string(&mut text).ok()?;
    let pid = text.trim().parse().ok()?;
    if pid > 1 {
        Some(pid)
    } else {
        None
    }
}

pub fn process_exists(pid: u32) -> bool {
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    // SAFETY: getpgid only reads the process table and sends no signal.
    let found = unsafe { libc::getpgid(pid) } != -1;
    found || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// `Some(pid)` while a holder holds an exclusive flock on `lock`.
pub fn lock_holder(lock: &Path) -> io::Result<Option<u32>> {
    let file = match File::open(lock) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // SAFETY: flock on an fd we own; released when `file` drops.
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
    if rc == 0 {
        return Ok(None);
    }
    let err = io::Error::last_os_error();
    if err.raw_os_error() != Some(libc::EWOULDBLOCK) {
        return Err(err);
    }
    Ok(read_lock_pid(lock).filter(|&pid| process_exists(pid)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_homes_are_refused_without_touching_them() {
        let home = PathBuf::from("/tmp/ahp-fake-home");
        // SAFETY: test-only environment. Restored before return.
        let prev = std::env::var_os("HOME");
        unsafe { std::env::set_var("HOME", &home) };
        let result_root = refuse_production_home(&home.join(".agend"));
        let result_nested = refuse_production_home(&home.join(".agend").join("run"));
        let result_other = refuse_production_home(&home.join(".agend-other"));
        let result_terminal = refuse_production_home(&home.join(".agend-terminal"));
        match prev {
            Some(value) => unsafe { std::env::set_var("HOME", value) },
            None => unsafe { std::env::remove_var("HOME") },
        }
        assert!(result_root.unwrap_err().contains("refusing"));
        assert!(result_nested.unwrap_err().contains("refusing"));
        assert!(result_terminal.unwrap_err().contains("refusing"));
        assert!(result_other.is_ok());
    }

    #[test]
    fn instance_ids_are_file_name_safe() {
        assert!(validate_instance_id("dev-1").is_ok());
        assert!(validate_instance_id("").is_err());
        assert!(validate_instance_id("-x").is_err());
        assert!(validate_instance_id("a/b").is_err());
    }
}
