//! The Device owns a private pipe to its worker. For Code the worker runs under hc, whose
//! terminal must never see that pipe. The Device's child relays the bytes until either end closes.

use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;
use tokio::net::{UnixListener, UnixStream as AsyncStream};

const ROUTE: &str = "BYOK_BOKI_RENDEZVOUS";
const WAIT: Duration = Duration::from_secs(20);
const MAX_ENV: usize = 1024 * 1024;

pub(super) fn enter() -> Option<io::Result<()>> {
    let mut args = env::args_os().skip(1);
    if args.next().as_deref() == Some("--hc-worker".as_ref()) {
        let (Some(dir), Some(peer)) = (args.next(), args.next()) else {
            return Some(Err(io::ErrorKind::InvalidInput.into()));
        };
        let Some(pid) = peer.to_str().and_then(|pid| pid.parse::<i32>().ok()) else {
            return Some(Err(io::ErrorKind::InvalidInput.into()));
        };
        return Some(agent(&PathBuf::from(dir), pid));
    }
    env::var_os(ROUTE).map(|dir| relay(&PathBuf::from(dir)))
}

fn handshake(f: impl Future<Output = io::Result<AsyncStream>>) -> io::Result<UnixStream> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let peer = rt.block_on(async { tokio::time::timeout(WAIT, f).await })??;
    let peer = peer.into_std()?;
    peer.set_nonblocking(false)?;
    Ok(peer)
}

fn verified(socket: AsyncStream, pid: i32) -> io::Result<AsyncStream> {
    if pid > 0 && socket.peer_cred()?.pid() == Some(pid) {
        Ok(socket)
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

/// Binding the data socket before contacting the desktop means the hc child never races its
/// creation. The desktop reports the expected pid from terminal.run over the control connection.
fn relay(dir: &Path) -> io::Result<()> {
    let mut peer = handshake(async {
        use tokio::io::AsyncReadExt;
        let listener = UnixListener::bind(dir.join("data"))?;
        let mut desktop = AsyncStream::connect(dir.join("start")).await?;
        let pid = desktop.read_i32().await?;
        verified(listener.accept().await?.0, pid)
    })?;

    // The Device already selected this environment. Reproduce it without exposing its contents in
    // the terminal's launch arguments, retaining hc's environment, or routing tools back here.
    let mut environment = Vec::new();
    for (name, value) in env::vars_os().filter(|(name, _)| name != ROUTE) {
        environment.extend_from_slice(name.as_bytes());
        environment.push(b'=');
        environment.extend_from_slice(value.as_bytes());
        environment.push(0);
    }
    if environment.len() > MAX_ENV {
        return Err(io::ErrorKind::InvalidData.into());
    }
    peer.write_all(&(environment.len() as u32).to_be_bytes())?;
    peer.write_all(&environment)?;
    drop(environment);

    let mut to = peer.try_clone()?;
    std::thread::Builder::new().spawn(move || {
        let _ = io::copy(&mut io::stdin().lock(), &mut to);
        let _ = to.shutdown(Shutdown::Write);
    })?;
    let mut buffer = [0u8; 64 * 1024];
    let mut device = io::stdout().lock();
    loop {
        let len = peer.read(&mut buffer)?;
        if len == 0 {
            return Ok(());
        }
        device.write_all(&buffer[..len])?;
        device.flush()?;
    }
}

fn agent(dir: &Path, proxy: i32) -> io::Result<()> {
    let mut peer =
        handshake(async { verified(AsyncStream::connect(dir.join("data")).await?, proxy) })?;
    peer.set_read_timeout(Some(WAIT))?;
    let mut size = [0u8; 4];
    peer.read_exact(&mut size)?;
    let size = u32::from_be_bytes(size) as usize;
    if size > MAX_ENV {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut data = vec![0u8; size];
    peer.read_exact(&mut data)?;
    peer.set_read_timeout(None)?;
    let mut run = Command::new(env::current_exe()?);
    run.env_clear();
    for pair in data.split(|b| *b == 0).filter(|s| !s.is_empty()) {
        let at = pair
            .iter()
            .position(|b| *b == b'=')
            .ok_or(io::ErrorKind::InvalidData)?;
        let key = OsString::from_vec(pair[..at].to_vec());
        if key.is_empty() || key == ROUTE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        run.env(key, OsString::from_vec(pair[at + 1..].to_vec()));
    }
    // Keep the terminal's original pid. No driver or diagnostic stream is sent to its PTY.
    Err(run
        .stdin(OwnedFd::from(peer.try_clone()?))
        .stdout(OwnedFd::from(peer))
        .stderr(Stdio::null())
        .exec())
}
