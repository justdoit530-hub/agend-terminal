//! Spawns the agent on a PTY and keeps the slave open so a fast-exiting
//! process on macOS does not lose output that the reader has not consumed yet.
//!
//! Adapted from suzuke/AgEnD crates/agend-holder/src/pty.rs (Apache-2.0).
//! portable-pty calls `setsid` in the child, so the agent's process group id
//! is its pid. Shutdown signals that group.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};

use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize, SlavePty};

pub const DEFAULT_TERM: &str = "xterm-256color";
const DEFAULT_PATH: &str = "/usr/bin:/bin";

pub struct Spawned {
    pub pid: u32,
    pub master: Box<dyn MasterPty + Send>,
    pub reader: Box<dyn Read + Send>,
    /// Held until the reader is dropped so the last slave close cannot discard
    /// unread output.
    pub slave: Box<dyn SlavePty + Send>,
    pub input: Sender<Vec<u8>>,
}

pub fn agent_env(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut out = env.clone();
    out.entry("TERM".into())
        .or_insert_with(|| DEFAULT_TERM.into());
    out.entry("PATH".into())
        .or_insert_with(|| DEFAULT_PATH.into());
    out
}

pub fn spawn(
    argv: &[String],
    env: &BTreeMap<String, String>,
    cwd: &Path,
    rows: u16,
    cols: u16,
) -> Result<Spawned, String> {
    let program = argv
        .first()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| "spawn argv must start with a program".to_string())?;
    if !cwd.is_dir() {
        return Err(format!(
            "working directory {} is not a directory",
            cwd.display()
        ));
    }
    let pair = native_pty_system()
        .openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| format!("openpty: {e}"))?;
    let reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| format!("pty reader: {e}"))?;
    let writer = pair
        .master
        .take_writer()
        .map_err(|e| format!("pty writer: {e}"))?;
    let mut cmd = CommandBuilder::new(program);
    cmd.args(argv.iter().skip(1));
    cmd.env_clear();
    for (key, value) in agent_env(env) {
        cmd.env(key, value);
    }
    cmd.cwd(cwd);
    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| format!("spawn {program}: {e}"))?;
    let pid = child
        .process_id()
        .ok_or_else(|| "spawned agent has no pid".to_string())?;
    // The holder reaps this child itself (`exit::wait` / `exit::reap`).
    // Dropping the handle does not signal it.
    drop(child);

    let (input, rx) = std::sync::mpsc::channel();
    // fire-and-forget: writes PTY input until the sender is dropped at shutdown
    std::thread::Builder::new()
        .name("pty-writer".into())
        .spawn(move || write_loop(writer, rx))
        .map_err(|e| format!("spawn pty-writer: {e}"))?;

    Ok(Spawned {
        pid,
        master: pair.master,
        reader,
        slave: pair.slave,
        input,
    })
}

fn write_loop(mut writer: Box<dyn Write + Send>, rx: Receiver<Vec<u8>>) {
    while let Ok(bytes) = rx.recv() {
        if writer
            .write_all(&bytes)
            .and_then(|()| writer.flush())
            .is_err()
        {
            break;
        }
    }
}

/// Reads PTY output. The slave guard stays alive for the thread's life.
pub fn read_output(mut reader: Box<dyn Read + Send>, mut on_bytes: impl FnMut(&[u8])) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => on_bytes(&buf[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) if e.raw_os_error() == Some(libc::EIO) => break,
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_term_and_path_are_filled() {
        let env = agent_env(&BTreeMap::new());
        assert_eq!(env.get("TERM").map(String::as_str), Some(DEFAULT_TERM));
        assert_eq!(env.get("PATH").map(String::as_str), Some(DEFAULT_PATH));
    }
}
