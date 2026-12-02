//! Synchronous holder client used by `holder_probe` and the integration tests.
//!
//! Adapted from suzuke/AgEnD crates/agend-holder/src/client.rs (Apache-2.0).

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::protocol::{self, ProtocolVersion, Request, Response};

pub struct HolderClient {
    writer: UnixStream,
    pending: Vec<u8>,
}

impl HolderClient {
    pub fn connect(socket: &Path) -> io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        Ok(Self {
            writer: stream,
            pending: Vec::new(),
        })
    }

    pub fn hello(&mut self, versions: &[ProtocolVersion]) -> io::Result<Response> {
        self.send(&Request::Hello {
            versions: versions.to_vec(),
        })?;
        self.recv_required(protocol::HELLO_TIMEOUT)
    }

    pub fn spawn(
        &mut self,
        argv: &[String],
        env: &BTreeMap<String, String>,
        cwd: &str,
        cols: u16,
        rows: u16,
    ) -> io::Result<Response> {
        self.send(&Request::Spawn {
            argv: argv.to_vec(),
            env: env.clone(),
            cwd: cwd.to_string(),
            cols,
            rows,
        })?;
        self.recv_required(Duration::from_secs(5))
    }

    pub fn snapshot(&mut self) -> io::Result<Response> {
        self.send(&Request::Snapshot)?;
        self.recv_required(Duration::from_secs(5))
    }

    pub fn key(&mut self, name: &str) -> io::Result<Response> {
        self.send(&Request::Key {
            name: name.to_string(),
        })?;
        self.recv_required(Duration::from_secs(5))
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> io::Result<Response> {
        self.send(&Request::Resize { cols, rows })?;
        self.recv_required(Duration::from_secs(5))
    }

    pub fn subscribe(&mut self) -> io::Result<Response> {
        self.send(&Request::Subscribe)?;
        self.recv_required(Duration::from_secs(5))
    }

    pub fn shutdown(&mut self) -> io::Result<Response> {
        self.send(&Request::Shutdown)?;
        self.recv_required(Duration::from_secs(5))
    }

    pub fn send(&mut self, request: &Request) -> io::Result<()> {
        let line = protocol::to_line(request).map_err(io::Error::other)?;
        self.writer.write_all(&line)?;
        self.writer.flush()
    }

    /// Writes raw bytes (used to exceed the 1 MiB line limit).
    pub fn send_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.writer.write_all(bytes)?;
        self.writer.flush()
    }

    pub fn recv(&mut self, timeout: Duration) -> io::Result<Option<Response>> {
        let line = match self.read_line(timeout)? {
            Some(line) => line,
            None => return Ok(None),
        };
        serde_json::from_slice(&line)
            .map(Some)
            .map_err(io::Error::other)
    }

    pub fn recv_required(&mut self, timeout: Duration) -> io::Result<Response> {
        self.recv(timeout)?
            .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "no reply from holder"))
    }

    fn read_line(&mut self, timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(end) = self.pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=end).collect();
                return Ok(Some(line));
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            self.writer.set_read_timeout(Some(left))?;
            let mut buf = [0u8; 8192];
            match self.writer.read(&mut buf) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "holder closed the connection",
                    ));
                }
                Ok(n) => self.pending.extend_from_slice(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(None);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
    }
}

use std::io::Read;
