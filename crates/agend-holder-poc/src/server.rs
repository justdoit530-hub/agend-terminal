//! One Unix-socket client at a time. A new connection that finishes `hello`
//! closes the previous one. The screen is the alacritty grid; disconnect
//! does not drop it and does not replay raw bytes.
//!
//! Adapted from suzuke/AgEnD crates/agend-holder/src/server.rs (Apache-2.0),
//! cut down to protocol 1.0.

use std::io::{self, BufRead, BufReader, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use portable_pty::{MasterPty, PtySize};

use crate::exit::Exited;
use crate::protocol::{self, Request, Response};
use crate::pty::{self, Spawned};
use crate::screen::Screen;

const ACCEPT_TICK: Duration = Duration::from_millis(20);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

struct Conn {
    id: u64,
    tx: Sender<Vec<u8>>,
    stream: UnixStream,
    subscribed: bool,
}

struct Agent {
    pid: u32,
    master: Box<dyn MasterPty + Send>,
    input: Sender<Vec<u8>>,
    /// Keeps the PTY slave open so macOS does not discard unread output.
    _slave: Box<dyn portable_pty::SlavePty + Send>,
}

struct State {
    screen: Screen,
    agent: Option<Agent>,
    spawned: bool,
    exited: Option<Exited>,
    conn: Option<Conn>,
    next_id: u64,
    stop: bool,
}

struct Shared {
    home: PathBuf,
    state: Mutex<State>,
}

pub fn serve(listener: UnixListener, home: PathBuf) {
    let shared = Arc::new(Shared {
        home,
        state: Mutex::new(State {
            screen: Screen::new(24, 80),
            agent: None,
            spawned: false,
            exited: None,
            conn: None,
            next_id: 1,
            stop: false,
        }),
    });
    let _ = listener.set_nonblocking(true);
    loop {
        if lock(&shared.state).stop || !shared.home.exists() {
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                // accept() on a nonblocking listener returns a nonblocking
                // socket. The protocol reader blocks until a full line arrives.
                let _ = stream.set_nonblocking(false);
                let shared = Arc::clone(&shared);
                // fire-and-forget: ends when the socket closes or a newer client takes over
                let _ = std::thread::Builder::new()
                    .name("connection".into())
                    .spawn(move || connection(shared, stream));
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                std::thread::sleep(ACCEPT_TICK);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => {
                eprintln!("accept failed: {e}");
                break;
            }
        }
    }
    lock(&shared.state).stop = true;
    stop_agent(&shared);
}

fn connection(shared: Arc<Shared>, stream: UnixStream) {
    let Ok(read_half) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(read_half);
    let mut line = Vec::new();
    match read_line(
        &mut reader,
        &mut line,
        Some(Instant::now() + protocol::HELLO_TIMEOUT),
    ) {
        Ok(true) => {}
        Err(e) if e.kind() == io::ErrorKind::InvalidData => {
            let _ = write_direct(
                &stream,
                &Response::error("request_too_large", e.to_string()),
            );
            return;
        }
        _ => return,
    }
    let versions = match serde_json::from_slice::<Request>(&line) {
        Ok(Request::Hello { versions }) => versions,
        _ => {
            let _ = write_direct(
                &stream,
                &Response::error("expected_hello", "the first request must be hello"),
            );
            return;
        }
    };
    let Some(version) = protocol::select_version(&versions) else {
        let _ = write_direct(
            &stream,
            &Response::VersionMismatch {
                message: "holder POC supports protocol 1.0 only".into(),
            },
        );
        return;
    };
    let _ = stream.set_read_timeout(None);

    let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
    let Ok(writer) = stream.try_clone() else {
        return;
    };
    let Ok(control) = stream.try_clone() else {
        return;
    };
    // fire-and-forget: writes queued replies until this connection's sender is dropped
    let _ = std::thread::Builder::new()
        .name("connection-writer".into())
        .spawn(move || write_replies(writer, rx));

    let id = {
        let mut state = lock(&shared.state);
        if state.stop {
            let _ = tx.send(must_line(&Response::error(
                "stopping",
                "holder is stopping",
            )));
            return;
        }
        let id = state.next_id;
        state.next_id += 1;
        if let Some(old) = state.conn.take() {
            let _ = old.stream.shutdown(Shutdown::Both);
        }
        state.conn = Some(Conn {
            id,
            tx: tx.clone(),
            stream: control,
            subscribed: false,
        });
        let _ = tx.send(must_line(&Response::Hello { selected: version }));
        id
    };

    loop {
        match read_line(&mut reader, &mut line, None) {
            Ok(true) => {}
            Ok(false) => break,
            Err(e) if e.kind() == io::ErrorKind::InvalidData => {
                reply(
                    &shared,
                    id,
                    &Response::error("request_too_large", e.to_string()),
                );
                break;
            }
            Err(_) => break,
        }
        let parsed = serde_json::from_slice::<Request>(&line);
        let mut state = lock(&shared.state);
        if state.conn.as_ref().map(|conn| conn.id) != Some(id) {
            return;
        }
        if state.stop {
            send_locked(&state, &Response::error("stopping", "holder is stopping"));
            break;
        }
        let request = match parsed {
            Ok(request) => request,
            Err(e) => {
                send_locked(&state, &Response::error("bad_request", e.to_string()));
                continue;
            }
        };
        if matches!(request, Request::Spawn { .. }) {
            drop(state);
            let _ = begin_spawn(&shared, id, request);
            continue;
        }
        let outcome = dispatch(&mut state, request);
        if outcome.stop {
            state.stop = true;
            break;
        }
    }

    let mut state = lock(&shared.state);
    if state.conn.as_ref().map(|conn| conn.id) == Some(id) {
        state.conn = None;
    }
}

struct Outcome {
    stop: bool,
}

fn dispatch(state: &mut State, request: Request) -> Outcome {
    match request {
        Request::Hello { .. } => {
            send_locked(
                state,
                &Response::error("unexpected_hello", "already said hello"),
            );
            Outcome { stop: false }
        }
        Request::Spawn { .. } => Outcome { stop: false },
        Request::Snapshot => {
            send_locked(state, &snapshot(state));
            if let Some(exited) = state.exited.clone() {
                send_locked(state, &exited.to_response());
            }
            Outcome { stop: false }
        }
        Request::Subscribe => {
            if let Some(conn) = state.conn.as_mut() {
                conn.subscribed = true;
            }
            send_locked(state, &Response::Subscribed);
            Outcome { stop: false }
        }
        Request::Resize { cols, rows } => {
            resize(state, cols, rows);
            Outcome { stop: false }
        }
        Request::Key { name } => {
            write_key(state, &name);
            Outcome { stop: false }
        }
        Request::Shutdown => {
            send_locked(state, &Response::ShuttingDown);
            Outcome { stop: true }
        }
    }
}

/// Spawn entry used by `connection` so the mutex is not held across openpty.
fn begin_spawn(shared: &Arc<Shared>, id: u64, request: Request) -> bool {
    let Request::Spawn {
        argv,
        env,
        cwd,
        cols,
        rows,
    } = request
    else {
        return false;
    };
    {
        let state = lock(&shared.state);
        if state.conn.as_ref().map(|c| c.id) != Some(id) {
            return false;
        }
        if state.spawned {
            send_locked(
                &state,
                &Response::error("already_spawned", "this holder already spawned an agent"),
            );
            return false;
        }
        if let Some(message) = validate_size(cols, rows) {
            send_locked(&state, &Response::error("invalid_size", message));
            return false;
        }
        if state.stop {
            send_locked(&state, &Response::error("stopping", "holder is stopping"));
            return false;
        }
    }
    let spawned = pty::spawn(&argv, &env, Path::new(&cwd), rows, cols);
    let mut state = lock(&shared.state);
    if state.conn.as_ref().map(|c| c.id) != Some(id) {
        if let Ok(spawned) = spawned {
            kill_spawned(&spawned);
        }
        return false;
    }
    let spawned = match spawned {
        Ok(spawned) => spawned,
        Err(message) => {
            send_locked(&state, &Response::error("spawn_failed", message));
            return false;
        }
    };
    if state.stop || state.spawned {
        kill_spawned(&spawned);
        send_locked(
            &state,
            &Response::error(
                if state.spawned {
                    "already_spawned"
                } else {
                    "stopping"
                },
                "spawn was not committed",
            ),
        );
        return false;
    }
    commit_spawn(shared, &mut state, spawned, cols, rows);
    false
}

fn commit_spawn(shared: &Arc<Shared>, state: &mut State, spawned: Spawned, cols: u16, rows: u16) {
    let pid = spawned.pid;
    state.screen.resize(rows, cols);
    let reader = spawned.reader;
    let watch = Arc::clone(shared);
    // fire-and-forget: reads this agent's PTY until EOF, then the thread ends
    let _ = std::thread::Builder::new()
        .name("pty-reader".into())
        .spawn(move || {
            pty::read_output(reader, |bytes| on_output(&watch, bytes));
        });
    let watch = Arc::clone(shared);
    // fire-and-forget: blocks in waitid until the agent exits; shutdown reaps
    let _ = std::thread::Builder::new()
        .name("exit-waiter".into())
        .spawn(move || {
            let exited = crate::exit::wait(pid);
            lock(&watch.state).exited = Some(exited);
        });
    state.agent = Some(Agent {
        pid,
        master: spawned.master,
        input: spawned.input,
        _slave: spawned.slave,
    });
    state.spawned = true;
    send_locked(state, &Response::Spawned { pid });
}

fn on_output(shared: &Shared, bytes: &[u8]) {
    let mut state = lock(&shared.state);
    state.screen.process(bytes);
    let frame = state
        .conn
        .as_ref()
        .filter(|conn| conn.subscribed)
        .map(|conn| (conn.tx.clone(), encode_output(bytes)));
    drop(state);
    if let Some((tx, line)) = frame {
        let _ = tx.send(line);
    }
}

fn encode_output(bytes: &[u8]) -> Vec<u8> {
    use base64::Engine;
    must_line(&Response::Output {
        bytes: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

fn resize(state: &mut State, cols: u16, rows: u16) {
    if let Some(message) = validate_size(cols, rows) {
        send_locked(state, &Response::error("invalid_size", message));
        return;
    }
    if let Some(agent) = state.agent.as_ref() {
        if let Err(e) = agent.master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        }) {
            send_locked(state, &Response::error("resize_failed", e.to_string()));
            return;
        }
    }
    state.screen.resize(rows, cols);
    send_locked(state, &Response::Resized { cols, rows });
}

fn write_key(state: &State, name: &str) {
    let Some(bytes) = protocol::key_bytes(name) else {
        send_locked(
            state,
            &Response::error("unknown_key", format!("key {name:?} is not allowed")),
        );
        return;
    };
    let Some(agent) = state.agent.as_ref() else {
        send_locked(
            state,
            &Response::error("not_spawned", "no agent is running"),
        );
        return;
    };
    if agent.input.send(bytes.to_vec()).is_err() {
        send_locked(
            state,
            &Response::error("pty_closed", "the PTY writer has stopped"),
        );
        return;
    }
    send_locked(
        state,
        &Response::KeyOk {
            name: name.to_string(),
        },
    );
}

fn snapshot(state: &State) -> Response {
    let (rows, cols) = state.screen.size();
    Response::Snapshot {
        screen: state.screen.text(),
        cursor: state.screen.cursor(),
        cols,
        rows,
    }
}

fn validate_size(cols: u16, rows: u16) -> Option<&'static str> {
    if (1..=1000).contains(&cols) && (1..=1000).contains(&rows) {
        None
    } else {
        Some("cols and rows must be between 1 and 1000")
    }
}

fn stop_agent(shared: &Shared) {
    let pid = lock(&shared.state).agent.as_ref().map(|agent| agent.pid);
    if let Some(pid) = pid {
        if lock(&shared.state).exited.is_none() {
            signal_group(pid, libc::SIGHUP);
            wait_exited(shared, SHUTDOWN_GRACE);
        }
        signal_group(pid, libc::SIGKILL);
        wait_exited(shared, Duration::from_secs(2));
        crate::exit::reap(pid);
    }
    lock(&shared.state).agent.take();
}

fn wait_exited(shared: &Shared, limit: Duration) {
    let deadline = Instant::now() + limit;
    while lock(&shared.state).exited.is_none() && Instant::now() < deadline {
        std::thread::sleep(ACCEPT_TICK);
    }
}

fn signal_group(pid: u32, signal: libc::c_int) {
    let Ok(pgid) = libc::pid_t::try_from(pid) else {
        return;
    };
    if pgid <= 1 {
        return;
    }
    // SAFETY: kill(2) on the negative of a process group this holder created.
    unsafe { libc::kill(-pgid, signal) };
}

fn kill_spawned(spawned: &Spawned) {
    signal_group(spawned.pid, libc::SIGKILL);
    crate::exit::reap(spawned.pid);
}

fn reply(shared: &Shared, id: u64, response: &Response) {
    let state = lock(&shared.state);
    if state.conn.as_ref().map(|conn| conn.id) == Some(id) {
        send_locked(&state, response);
    }
}

fn send_locked(state: &State, response: &Response) {
    if let Some(conn) = state.conn.as_ref() {
        let _ = conn.tx.send(must_line(response));
    }
}

fn must_line(response: &Response) -> Vec<u8> {
    protocol::to_line(response).unwrap_or_else(|_| b"{}\n".to_vec())
}

fn write_direct(stream: &UnixStream, response: &Response) -> io::Result<()> {
    let mut stream = stream;
    stream.write_all(&must_line(response))
}

fn write_replies(mut stream: UnixStream, rx: Receiver<Vec<u8>>) {
    while let Ok(line) = rx.recv() {
        if stream.write_all(&line).is_err() {
            break;
        }
    }
    let _ = stream.shutdown(Shutdown::Both);
}

fn read_line(
    reader: &mut BufReader<UnixStream>,
    line: &mut Vec<u8>,
    deadline: Option<Instant>,
) -> io::Result<bool> {
    line.clear();
    loop {
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(false);
            }
            reader.get_ref().set_read_timeout(Some(left))?;
        } else {
            reader.get_ref().set_read_timeout(None)?;
        }
        let buf = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                // A read timeout is the hello deadline (checked at the top).
                // WouldBlock on a blocking socket is spurious; keep reading.
                continue;
            }
            Err(e) => return Err(e),
        };
        if buf.is_empty() {
            return Ok(false);
        }
        let (take, complete) = match buf.iter().position(|&byte| byte == b'\n') {
            Some(end) => (end + 1, true),
            None => (buf.len(), false),
        };
        line.extend_from_slice(&buf[..take]);
        reader.consume(take);
        if line.len() > protocol::MAX_REQUEST_LINE {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request line over 1 MiB",
            ));
        }
        if complete {
            return Ok(true);
        }
    }
}

fn lock(mutex: &Mutex<State>) -> MutexGuard<'_, State> {
    mutex.lock().unwrap_or_else(|poison| poison.into_inner())
}
