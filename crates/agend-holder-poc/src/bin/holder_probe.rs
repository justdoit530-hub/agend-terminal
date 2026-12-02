//! Client for the holder POC.
//! Subcommands: `start`, `spawn`, `snapshot`, `key`, `shutdown`, `demo`.
//! `start` holds the socket until this process dies, so a test can `kill -9`
//! it and reconnect from a new client.

fn main() -> std::process::ExitCode {
    #[cfg(not(unix))]
    {
        eprintln!("holder_probe: unix only");
        return std::process::ExitCode::from(2);
    }
    #[cfg(unix)]
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            std::process::ExitCode::from(1)
        }
    }
}

#[cfg(unix)]
fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("start") => start(&args[1..]),
        Some("spawn") => spawn_cmd(&args[1..]),
        Some("snapshot") => snapshot(&need(&args, 1)?),
        Some("key") => key(&need(&args, 1)?, &need(&args, 2)?),
        Some("shutdown") => shutdown(&need(&args, 1)?),
        Some("demo") => demo(),
        _ => Err("usage: holder_probe start|spawn|snapshot|key|shutdown|demo ...".into()),
    }
}

#[cfg(unix)]
use std::collections::BTreeMap;
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use agend_holder_poc::{agend_home, HolderClient, HolderPaths, ProtocolVersion, Response};

#[cfg(unix)]
fn need(args: &[String], index: usize) -> Result<String, String> {
    args.get(index)
        .cloned()
        .ok_or_else(|| format!("missing argument {index}"))
}

#[cfg(unix)]
fn paths(id: &str) -> Result<HolderPaths, String> {
    Ok(HolderPaths::new(&agend_home()?, id))
}

#[cfg(unix)]
fn holder_bin() -> Result<PathBuf, String> {
    if let Some(bin) = std::env::var_os("AGEND_BIN") {
        return Ok(PathBuf::from(bin));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let bin = exe
        .parent()
        .map(|dir| dir.join("agend-holder-poc"))
        .ok_or("cannot locate agend-holder-poc; set AGEND_BIN")?;
    if bin.is_file() {
        Ok(bin)
    } else {
        Err(format!("{} not found; set AGEND_BIN", bin.display()))
    }
}

#[cfg(unix)]
fn ensure_holder(id: &str) -> Result<HolderPaths, String> {
    let paths = paths(id)?;
    if paths.socket.exists() {
        return Ok(paths);
    }
    let home = agend_home()?;
    let mut child = Command::new(holder_bin()?)
        .arg(id)
        .env("AGEND_HOME", &home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn holder: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while !paths.socket.exists() {
        if Instant::now() >= deadline {
            return Err(format!("holder did not bind {}", paths.socket.display()));
        }
        if child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err("holder exited before binding".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(paths)
}

#[cfg(unix)]
fn connect(id: &str) -> Result<HolderClient, String> {
    let paths = paths(id)?;
    let mut client = HolderClient::connect(&paths.socket)
        .map_err(|e| format!("connect {}: {e}", paths.socket.display()))?;
    match client
        .hello(&[ProtocolVersion::V1_0])
        .map_err(|e| e.to_string())?
    {
        Response::Hello { .. } => Ok(client),
        other => Err(format!("hello failed: {other:?}")),
    }
}

#[cfg(unix)]
fn argv_after(args: &[String]) -> Result<Vec<String>, String> {
    let rest = args
        .iter()
        .position(|arg| arg == "--")
        .map(|index| &args[index + 1..])
        .ok_or("missing -- <program> [args...]")?;
    if rest.is_empty() {
        return Err("missing program after --".into());
    }
    Ok(rest.to_vec())
}

#[cfg(unix)]
fn start(args: &[String]) -> Result<(), String> {
    let id = need(args, 0)?;
    let argv = argv_after(args)?;
    ensure_holder(&id)?;
    let mut client = connect(&id)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let spawned = client
        .spawn(&argv, &BTreeMap::new(), &cwd.display().to_string(), 80, 24)
        .map_err(|e| e.to_string())?;
    let Response::Spawned { pid } = spawned else {
        return Err(format!("spawn failed: {spawned:?}"));
    };
    println!("pid={pid}");
    let _ = std::io::stdout().flush();
    while client.recv(Duration::from_secs(3600)).is_ok() {}
    Ok(())
}

#[cfg(unix)]
fn spawn_cmd(args: &[String]) -> Result<(), String> {
    let id = need(args, 0)?;
    let argv = argv_after(args)?;
    let mut client = connect(&id)?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let spawned = client
        .spawn(&argv, &BTreeMap::new(), &cwd.display().to_string(), 80, 24)
        .map_err(|e| e.to_string())?;
    println!("{spawned:?}");
    Ok(())
}

#[cfg(unix)]
fn snapshot(id: &str) -> Result<(), String> {
    let mut client = connect(id)?;
    println!("{:?}", client.snapshot().map_err(|e| e.to_string())?);
    Ok(())
}

#[cfg(unix)]
fn key(id: &str, name: &str) -> Result<(), String> {
    let mut client = connect(id)?;
    println!("{:?}", client.key(name).map_err(|e| e.to_string())?);
    Ok(())
}

#[cfg(unix)]
fn shutdown(id: &str) -> Result<(), String> {
    let mut client = connect(id)?;
    println!("{:?}", client.shutdown().map_err(|e| e.to_string())?);
    Ok(())
}

#[cfg(unix)]
fn demo() -> Result<(), String> {
    let home = PathBuf::from(format!("/tmp/ahp-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(&home).map_err(|e| e.to_string())?;
    let id = "demo";
    let mut holder = Command::new(holder_bin()?)
        .arg(id)
        .env("AGEND_HOME", &home)
        .env(
            "HOME",
            std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn holder: {e}"))?;
    let socket = home.join("run/holders/demo.sock");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !socket.exists() {
        if Instant::now() >= deadline {
            return Err("demo holder did not bind".into());
        }
        if holder.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err("demo holder exited early".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut client = HolderClient::connect(&socket).map_err(|e| e.to_string())?;
    client
        .hello(&[ProtocolVersion::V1_0])
        .map_err(|e| e.to_string())?;
    client
        .spawn(
            &[
                "/bin/sh".into(),
                "-c".into(),
                "echo DEMO_READY; exec /bin/cat".into(),
            ],
            &BTreeMap::new(),
            &home.display().to_string(),
            80,
            24,
        )
        .map_err(|e| e.to_string())?;
    drop(client);

    let started = Instant::now();
    let mut again = HolderClient::connect(&socket).map_err(|e| e.to_string())?;
    again
        .hello(&[ProtocolVersion::V1_0])
        .map_err(|e| e.to_string())?;
    let snap = again.snapshot().map_err(|e| e.to_string())?;
    println!("reconnect_ms={}", started.elapsed().as_millis());
    println!("rss_kb={}", rss(holder.id()).unwrap_or(0));
    if !format!("{snap:?}").contains("DEMO_READY") {
        eprintln!("demo snapshot missing DEMO_READY: {snap:?}");
    }
    let _ = again.shutdown();
    let _ = holder.wait();
    let _ = std::fs::remove_dir_all(&home);
    Ok(())
}

#[cfg(unix)]
fn rss(pid: u32) -> Option<u64> {
    let output = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}
