//! Records the agent's exit status without reaping it.
//!
//! Adapted from suzuke/AgEnD crates/agend-holder/src/exit.rs (Apache-2.0).
//! The ended agent stays a zombie (`waitid` with `WNOWAIT`) until shutdown
//! so its pid, and therefore its process group id, cannot be reused.
//! Shutdown sends SIGKILL to that group and only then reaps.

use crate::protocol::Response;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exited {
    pub code: Option<i32>,
    pub signal: Option<String>,
}

impl Exited {
    pub fn to_response(&self) -> Response {
        Response::Exited {
            code: self.code,
            signal: self.signal.clone(),
        }
    }
}

/// Blocks until `pid` (a child of this process) ends. Does not reap it.
pub fn wait(pid: u32) -> Exited {
    loop {
        // SAFETY: a zeroed siginfo_t is a valid out-parameter for waitid.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waitid on our own child's pid with a valid out pointer.
        let rc = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            // SAFETY: waitid filled `info` for this child.
            let status = unsafe { info.si_status() };
            return from_child_info(info.si_code, status);
        }
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            continue;
        }
        return Exited {
            code: None,
            signal: None,
        };
    }
}

pub fn reap(pid: u32) {
    let mut status = 0;
    // SAFETY: non-blocking waitpid on our own child's pid.
    unsafe { libc::waitpid(pid as libc::pid_t, &mut status, libc::WNOHANG) };
}

pub fn from_child_info(code: libc::c_int, status: libc::c_int) -> Exited {
    if code == libc::CLD_EXITED {
        Exited {
            code: Some(status),
            signal: None,
        }
    } else {
        Exited {
            code: None,
            signal: Some(signal_name(status)),
        }
    }
}

pub fn signal_name(signal: libc::c_int) -> String {
    const NAMES: &[(libc::c_int, &str)] = &[
        (libc::SIGHUP, "SIGHUP"),
        (libc::SIGINT, "SIGINT"),
        (libc::SIGQUIT, "SIGQUIT"),
        (libc::SIGILL, "SIGILL"),
        (libc::SIGTRAP, "SIGTRAP"),
        (libc::SIGABRT, "SIGABRT"),
        (libc::SIGBUS, "SIGBUS"),
        (libc::SIGFPE, "SIGFPE"),
        (libc::SIGKILL, "SIGKILL"),
        (libc::SIGUSR1, "SIGUSR1"),
        (libc::SIGSEGV, "SIGSEGV"),
        (libc::SIGUSR2, "SIGUSR2"),
        (libc::SIGPIPE, "SIGPIPE"),
        (libc::SIGALRM, "SIGALRM"),
        (libc::SIGTERM, "SIGTERM"),
    ];
    NAMES
        .iter()
        .find(|(number, _)| *number == signal)
        .map_or_else(|| format!("SIG{signal}"), |(_, name)| (*name).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_names_use_portable_names() {
        assert_eq!(signal_name(libc::SIGKILL), "SIGKILL");
        assert_eq!(signal_name(200), "SIG200");
    }

    #[test]
    fn real_child_stays_unreaped_until_reap() {
        #[allow(clippy::zombie_processes)]
        let child = std::process::Command::new("/bin/sh")
            .args(["-c", "exit 7"])
            .spawn()
            .expect("spawn");
        let pid = child.id();
        let exited = wait(pid);
        assert_eq!(wait(pid), exited);
        reap(pid);
        assert_eq!(exited.code, Some(7));
        assert_eq!(exited.signal, None);
    }
}
