//! Integration tests that start a real `agend-holder-poc` process.
//! Homes live under `/tmp/ahp-*` so the socket path stays under 100 bytes.

#![cfg(unix)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use agend_holder_poc::{read_lock_pid, HolderClient, ProtocolVersion, Response};

const HOLDER: &str = env!("CARGO_BIN_EXE_agend-holder-poc");
const PROBE: &str = env!("CARGO_BIN_EXE_holder_probe");

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Session {
    home: PathBuf,
    id: String,
    child: Child,
    agent: Option<u32>,
}

impl Session {
    fn start(id: &str) -> Self {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let home = PathBuf::from(format!("/tmp/ahp-{}-{id}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).expect("create home");
        let mut child = Command::new(HOLDER)
            .arg(id)
            .env("AGEND_HOME", &home)
            .env(
                "HOME",
                std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
            )
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn holder");
        let sock = home.join(format!("run/holders/{id}.sock"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !sock.exists() {
            if Instant::now() >= deadline {
                let err = read_stderr(&mut child);
                panic!("holder did not bind {}: {err}", sock.display());
            }
            if let Some(status) = child.try_wait().expect("try_wait") {
                let err = read_stderr(&mut child);
                panic!("holder exited {status}: {err}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Self {
            home,
            id: id.to_string(),
            child,
            agent: None,
        }
    }

    fn sock(&self) -> PathBuf {
        self.home.join(format!("run/holders/{}.sock", self.id))
    }

    fn lock(&self) -> PathBuf {
        self.home.join(format!("run/holders/{}.lock", self.id))
    }

    fn client(&self) -> HolderClient {
        let mut client = HolderClient::connect(&self.sock()).expect("connect");
        match client.hello(&[ProtocolVersion::V1_0]).expect("hello") {
            Response::Hello { selected } => assert_eq!(selected, ProtocolVersion::V1_0),
            other => panic!("hello: {other:?}"),
        }
        client
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Ok(mut client) = HolderClient::connect(&self.sock()) {
            let _ = client.hello(&[ProtocolVersion::V1_0]);
            let _ = client.shutdown();
        }
        std::thread::sleep(Duration::from_millis(50));
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        if let Some(pid) = self.agent {
            let _ = Command::new("kill")
                .args(["-9", &format!("-{pid}")])
                .stderr(Stdio::null())
                .stdout(Stdio::null())
                .status();
        }
        let _ = std::fs::remove_dir_all(&self.home);
    }
}

fn read_stderr(child: &mut Child) -> String {
    let mut err = String::new();
    if let Some(stderr) = child.stderr.as_mut() {
        let _ = stderr.read_to_string(&mut err);
    }
    err
}

fn alive(pid: u32) -> bool {
    let output = Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .expect("ps");
    let stat = String::from_utf8_lossy(&output.stdout);
    let stat = stat.trim();
    !stat.is_empty() && !stat.contains('Z')
}

fn group_gone(pid: u32) -> bool {
    assert!(pid > 1);
    !Command::new("kill")
        .args(["-0", &format!("-{pid}")])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .expect("kill")
        .success()
}

fn cat_argv() -> Vec<String> {
    vec![
        "/bin/sh".into(),
        "-c".into(),
        "echo HOLDER_READY; exec /bin/cat".into(),
    ]
}

fn spawn_cat(client: &mut HolderClient, cwd: &Path) -> u32 {
    match client
        .spawn(
            &cat_argv(),
            &BTreeMap::new(),
            &cwd.display().to_string(),
            80,
            24,
        )
        .expect("spawn")
    {
        Response::Spawned { pid } => pid,
        other => panic!("spawn: {other:?}"),
    }
}

fn wait_screen(client: &mut HolderClient, needle: &str) -> Response {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let snap = client.snapshot().expect("snapshot");
        if let Response::Snapshot { ref screen, .. } = snap {
            if screen.contains(needle) {
                return snap;
            }
        }
        if Instant::now() >= deadline {
            panic!("screen never contained {needle}: {snap:?}");
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn reconnect_preserves_agent_and_screen() {
    let mut session = Session::start("reconn");
    let mut client = session.client();
    let pid = spawn_cat(&mut client, &session.home);
    session.agent = Some(pid);
    wait_screen(&mut client, "HOLDER_READY");
    assert!(matches!(
        client.key("enter").unwrap(),
        Response::KeyOk { .. }
    ));
    assert!(matches!(client.key("y").unwrap(), Response::KeyOk { .. }));
    let before = wait_screen(&mut client, "y");
    let Response::Snapshot {
        screen: before_screen,
        ..
    } = before
    else {
        unreachable!();
    };
    drop(client);

    let mut again = session.client();
    let after = again.snapshot().expect("reconnect snapshot");
    let Response::Snapshot { screen, .. } = after else {
        panic!("snapshot: {after:?}");
    };
    assert_eq!(screen, before_screen);
    assert!(screen.contains("HOLDER_READY"));
    assert!(alive(pid), "agent pid {pid} should still be alive");
}

#[test]
fn client_process_death_does_not_kill_agent() {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let home = PathBuf::from(format!("/tmp/ahp-{}-death-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).unwrap();
    let mut probe = Command::new(PROBE)
        .args([
            "start",
            "death",
            "--",
            "/bin/sh",
            "-c",
            "echo HOLDER_READY; exec /bin/cat",
        ])
        .env("AGEND_HOME", &home)
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
        )
        .env("AGEND_BIN", HOLDER)
        .current_dir(&home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn probe");
    let agent = {
        let stdout = probe.stdout.take().expect("stdout");
        let mut line = String::new();
        BufReader::new(stdout)
            .read_line(&mut line)
            .expect("pid line");
        line.trim()
            .strip_prefix("pid=")
            .unwrap_or_else(|| panic!("probe stdout: {line:?}"))
            .parse::<u32>()
            .expect("pid")
    };
    let holder_pid = read_lock_pid(&home.join("run/holders/death.lock")).expect("holder pid");
    let _ = Command::new("kill")
        .args(["-9", &probe.id().to_string()])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .status();
    let _ = probe.wait();
    assert!(alive(holder_pid), "holder should survive client SIGKILL");
    assert!(alive(agent), "agent should survive client SIGKILL");

    let sock = home.join("run/holders/death.sock");
    let mut client = HolderClient::connect(&sock).expect("reconnect");
    client.hello(&[ProtocolVersion::V1_0]).unwrap();
    let snap = wait_screen(&mut client, "HOLDER_READY");
    assert!(format!("{snap:?}").contains("HOLDER_READY"));
    let _ = client.shutdown();
    let _ = Command::new("kill")
        .args(["-9", &holder_pid.to_string()])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .status();
    let _ = Command::new("kill")
        .args(["-9", &format!("-{agent}")])
        .stderr(Stdio::null())
        .stdout(Stdio::null())
        .status();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn new_connection_takes_over() {
    let session = Session::start("takeover");
    let mut first = session.client();
    let mut second = session.client();
    let closed = first.recv(Duration::from_secs(2));
    assert!(
        closed.is_err(),
        "first connection should be closed, got {closed:?}"
    );
    let snap = second.snapshot().expect("second snapshot");
    assert!(matches!(snap, Response::Snapshot { .. }));
}

#[test]
fn version_mismatch_rejected() {
    let session = Session::start("ver");
    let mut client = HolderClient::connect(&session.sock()).unwrap();
    client
        .send(&agend_holder_poc::Request::Hello {
            versions: vec![ProtocolVersion { major: 2, minor: 0 }],
        })
        .unwrap();
    match client.recv(Duration::from_secs(2)).unwrap() {
        Some(Response::VersionMismatch { .. }) => {}
        other => panic!("expected version_mismatch, got {other:?}"),
    }
    let eof = client.recv(Duration::from_secs(2));
    assert!(eof.is_err(), "connection should close, got {eof:?}");
}

#[test]
fn second_spawn_rejected() {
    let mut session = Session::start("twice");
    let mut client = session.client();
    let pid = spawn_cat(&mut client, &session.home);
    session.agent = Some(pid);
    match client
        .spawn(
            &cat_argv(),
            &BTreeMap::new(),
            &session.home.display().to_string(),
            80,
            24,
        )
        .unwrap()
    {
        Response::Error { code, .. } => assert_eq!(code, "already_spawned"),
        other => panic!("{other:?}"),
    }
    assert!(alive(pid));
}

#[test]
fn duplicate_holder_exits_1() {
    let mut session = Session::start("dup");
    let status = Command::new(HOLDER)
        .arg("dup")
        .env("AGEND_HOME", &session.home)
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
        )
        .output()
        .expect("second holder");
    assert_eq!(status.status.code(), Some(1), "{status:?}");
    assert!(session.child.try_wait().unwrap().is_none());
}

#[test]
fn shutdown_cleans_up() {
    let mut session = Session::start("stop");
    let mut client = session.client();
    let pid = spawn_cat(&mut client, &session.home);
    session.agent = Some(pid);
    wait_screen(&mut client, "HOLDER_READY");
    match client.shutdown().unwrap() {
        Response::ShuttingDown => {}
        other => panic!("{other:?}"),
    }
    let deadline = Instant::now() + Duration::from_secs(8);
    let status = loop {
        if let Some(status) = session.child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            panic!("holder did not exit");
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    assert_eq!(status.code(), Some(0));
    assert!(!session.sock().exists(), "socket should be removed");
    assert!(!session.lock().exists(), "lock should be removed");
    assert!(group_gone(pid), "agent process group {pid} should be gone");
    session.agent = None;
}

#[test]
fn exited_reported_on_reconnect() {
    let session = Session::start("exited");
    let mut client = session.client();
    match client
        .spawn(
            &["/bin/sh".into(), "-c".into(), "echo BYE; exit 3".into()],
            &BTreeMap::new(),
            &session.home.display().to_string(),
            80,
            24,
        )
        .unwrap()
    {
        Response::Spawned { .. } => {}
        other => panic!("{other:?}"),
    }
    drop(client);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let mut again = session.client();
        let snap = again.snapshot().expect("snapshot");
        let exited = again.recv(Duration::from_millis(200));
        if let Ok(Some(Response::Exited { code, .. })) = &exited {
            let Response::Snapshot { screen, .. } = snap else {
                panic!("{snap:?}");
            };
            assert!(screen.contains("BYE"), "{screen}");
            assert_eq!(*code, Some(3));
            return;
        }
        if Instant::now() >= deadline {
            panic!("no exited after snapshot: last={exited:?} snap={snap:?}");
        }
        drop(again);
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[test]
fn refuses_production_home() {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let root = PathBuf::from(format!("/tmp/ahp-{}-fakehome-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".agend")).unwrap();
    std::fs::create_dir_all(root.join(".agend-terminal").join("nested")).unwrap();
    for home in [
        root.join(".agend"),
        root.join(".agend").join("sub"),
        root.join(".agend-terminal").join("nested"),
    ] {
        if home.ends_with("sub") {
            std::fs::create_dir_all(&home).unwrap();
        }
        let output = Command::new(HOLDER)
            .arg("prod")
            .env("HOME", &root)
            .env("AGEND_HOME", &home)
            .output()
            .expect("run holder");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{home:?} stderr={stderr}");
        assert!(stderr.contains("refusing"), "{stderr}");
        assert!(
            !home.join("run").exists(),
            "must not create files in {home:?}"
        );
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn request_too_large() {
    let session = Session::start("big");
    let mut client = session.client();
    let mut bytes = vec![b'x'; (1 << 20) + 8];
    bytes.push(b'\n');
    client.send_raw(&bytes).unwrap();
    match client.recv(Duration::from_secs(5)).unwrap() {
        Some(Response::Error { code, .. }) => assert_eq!(code, "request_too_large"),
        other => panic!("{other:?}"),
    }
    let eof = client.recv(Duration::from_secs(2));
    assert!(eof.is_err(), "connection should close, got {eof:?}");
}
