//! The model server: lifecycle, Unix socket, request loop.
//!
//! One binary, two modes. `tinycli serve` runs the server; every other
//! command is a client. The server loads the active model once and keeps
//! it in memory; generations are serialized (one connection handled fully
//! before the next is accepted).

use crate::ipc::{GenerateRequest, StreamEvent};
use crate::model::{self, LoadedModel};
use anyhow::{Context, Result};
use std::io::{BufWriter, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::sync::atomic::{AtomicBool, Ordering};

pub fn socket_path() -> PathBuf {
    model::cache_dir().join("tinycli.sock")
}

fn lock_path() -> PathBuf {
    model::cache_dir().join("tinycli.lock")
}

fn pid_path() -> PathBuf {
    model::cache_dir().join("tinycli.pid")
}

fn pid_alive(pid: u32) -> bool {
    // kill(pid, 0) checks existence without sending a signal.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

/// The pid of the running server, if any. A stale pid file is cleaned up.
pub fn server_status() -> Result<Option<u32>> {
    let path = pid_path();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Ok(None);
    };
    let pid: u32 = match text.trim().parse() {
        Ok(p) => p,
        Err(_) => {
            let _ = std::fs::remove_file(&path);
            return Ok(None);
        }
    };
    if pid_alive(pid) {
        Ok(Some(pid))
    } else {
        let _ = std::fs::remove_file(&path);
        Ok(None)
    }
}

fn try_connect() -> bool {
    UnixStream::connect(socket_path()).is_ok()
}

/// Make sure a server is running, spawning one implicitly if needed.
/// Returns the socket path.
pub fn ensure_running() -> Result<PathBuf> {
    if try_connect() {
        return Ok(socket_path());
    }
    // A socket file with no listener behind it is stale; remove it so the
    // new server can bind.
    let _ = std::fs::remove_file(socket_path());

    // Only one server at a time: claim the lockfile. If another process
    // holds it and is alive, wait for its socket instead of spawning.
    let lock = lock_path();
    std::fs::create_dir_all(model::cache_dir())?;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
    {
        Ok(mut f) => {
            let _ = writeln!(f, "{}", std::process::id());
        }
        Err(_) => {
            // Someone else is starting (or running) the server. Wait for it.
            for _ in 0..100 {
                if try_connect() {
                    return Ok(socket_path());
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            // The lock holder never produced a socket: it may have died.
            // Take over.
            let _ = std::fs::remove_file(&lock);
            return ensure_running();
        }
    }

    let exe = std::env::current_exe()?;
    let child = Command::new(exe)
        .arg("serve")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0)
        .spawn()
        .context("failed to spawn the model server")?;
    // The child is detached (new process group, no stdio); we don't wait
    // on it. But keep the handle out of scope without killing it — by
    // default a spawned child is not killed on drop.
    drop(child);

    for _ in 0..300 {
        if try_connect() {
            return Ok(socket_path());
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    anyhow::bail!("model server did not start in 30s; run `tinycli serve` to see the error");
}

/// Run the server in the foreground. Loads the model once, then serves
/// generations until SIGTERM/SIGINT.
pub fn run_server() -> Result<ExitCode> {
    if let Some(pid) = server_status()? {
        eprintln!("tinycli: server already running (pid {pid})");
        return Ok(ExitCode::FAILURE);
    }
    let model_path = model::active_model_path()?.ok_or_else(|| {
        anyhow::anyhow!("no model configured — run `tinycli init` first")
    })?;
    if !model_path.exists() {
        anyhow::bail!(
            "configured model is missing: {} — run `tinycli init`",
            model_path.display()
        );
    }

    let term = std::sync::Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGTERM, std::sync::Arc::clone(&term))?;
    signal_hook::flag::register(signal_hook::consts::SIGINT, std::sync::Arc::clone(&term))?;

    eprintln!("tinycli: loading model {} …", model_path.display());
    let loaded = LoadedModel::load(&model_path)?;
    eprintln!("tinycli: model loaded, listening on {}", socket_path().display());

    std::fs::create_dir_all(model::cache_dir())?;
    let _ = std::fs::remove_file(socket_path());
    let listener = UnixListener::bind(socket_path()).with_context(|| {
        format!(
            "cannot bind socket at {}",
            socket_path().display()
        )
    })?;
    listener.set_nonblocking(true)?;
    std::fs::write(pid_path(), std::process::id().to_string())?;

    while !term.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(e) = handle_connection(stream, &loaded) {
                    eprintln!("tinycli: connection failed: {e:#}");
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => {
                eprintln!("tinycli: accept failed: {e}");
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }

    // Clean shutdown: remove the socket, lock, and pid files.
    let _ = std::fs::remove_file(socket_path());
    let _ = std::fs::remove_file(lock_path());
    let _ = std::fs::remove_file(pid_path());
    eprintln!("tinycli: server stopped");
    Ok(ExitCode::SUCCESS)
}

fn handle_connection(mut stream: UnixStream, loaded: &LoadedModel) -> Result<()> {
    // The client sends one JSON request, then shuts down its write side.
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf)?;
    let req: GenerateRequest = serde_json::from_slice(&buf).context("bad request JSON")?;

    let mut writer = BufWriter::new(stream.try_clone()?);
    let params = req.params;
    let system = req.system.as_deref();
    let result = loaded.generate(system, &req.prompt, &params, &mut |piece| {
        let event = StreamEvent::Token {
            text: piece.to_string(),
        };
        if let Ok(line) = serde_json::to_string(&event) {
            let _ = writeln!(writer, "{line}");
            let _ = writer.flush();
        }
    });
    match result {
        Ok(stats) => {
            let event = StreamEvent::Done {
                tokens: stats.tokens,
                elapsed_ms: stats.elapsed_ms,
            };
            writeln!(writer, "{}", serde_json::to_string(&event)?)?;
        }
        Err(e) => {
            let event = StreamEvent::Error {
                message: format!("{e:#}"),
            };
            writeln!(writer, "{}", serde_json::to_string(&event)?)?;
        }
    }
    writer.flush()?;
    Ok(())
}

/// Stop the background server. Returns true if one was running.
pub fn stop_server() -> Result<bool> {
    let Some(pid) = server_status()? else {
        let _ = std::fs::remove_file(socket_path());
        let _ = std::fs::remove_file(lock_path());
        return Ok(false);
    };
    unsafe {
        libc::kill(pid as i32, libc::SIGTERM);
    }
    for _ in 0..50 {
        if !pid_alive(pid) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if pid_alive(pid) {
        unsafe {
            libc::kill(pid as i32, libc::SIGKILL);
        }
    }
    let _ = std::fs::remove_file(socket_path());
    let _ = std::fs::remove_file(lock_path());
    let _ = std::fs::remove_file(pid_path());
    Ok(true)
}
