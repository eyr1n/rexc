//! Reaching a Rex server.
//!
//! Over SSH this does what the official `rex` CLI does: ask the remote
//! `rex server status --json` for the server's Unix socket, then forward
//! that socket to a local one with `ssh -N -L`. Every WebSocket, control and
//! data alike, is a new connection to the local socket.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use percent_encoding::percent_decode_str;
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::net::UnixStream;
use tokio::process::{Child, Command};

use crate::{Error, Result};

/// Where `rex` is commonly installed when it isn't on the non-interactive
/// SSH PATH: the user install script, Homebrew on Apple silicon and Intel,
/// and the copy inside Rex.app.
const REMOTE_REX_CANDIDATES: &[&str] = &[
    "rex",
    "$HOME/.local/bin/rex",
    "/opt/homebrew/bin/rex",
    "/usr/local/bin/rex",
    "/Applications/Rex.app/Contents/Helpers/Rex Server.rex/Contents/MacOS/rex",
];

/// SSH options the official CLI uses. BatchMode means key or agent
/// authentication only: there is no terminal to type a password into while
/// the client owns the screen.
const SSH_COMMON: &[&str] = &[
    "-T",
    "-o", "BatchMode=yes",
    "-o", "ForwardAgent=no",
    "-o", "ServerAliveInterval=15",
    "-o", "ServerAliveCountMax=5",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// `ssh://[user@]host[:port]` or an ssh_config host alias.
    Ssh { destination: String },
    /// A Unix socket on this machine, such as one forwarded by hand.
    Unix(PathBuf),
}

impl Endpoint {
    /// Parse what the user typed: `unix:///path`, `ssh://...`, or a bare
    /// SSH destination such as `build-box` or `alice@build`.
    pub fn parse(s: &str) -> Result<Self> {
        if let Some(path) = s.strip_prefix("unix://") {
            return Ok(Self::Unix(PathBuf::from(percent_decode_str(path).decode_utf8_lossy().into_owned())));
        }
        if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("ws://") || s.starts_with("wss://") {
            return Err(Error::Protocol(format!("{s}: HTTP(S) servers are not supported yet; use SSH")));
        }
        if s.is_empty() || s.starts_with('-') {
            return Err(Error::Protocol(format!("invalid server {s:?}")));
        }
        Ok(Self::Ssh { destination: s.to_owned() })
    }
}

/// An open route to a server. Dropping it tears the SSH tunnel down.
pub struct Transport {
    socket: PathBuf,
    _tunnel: Option<Tunnel>,
}

impl Transport {
    pub async fn connect(endpoint: &Endpoint) -> Result<Self> {
        match endpoint {
            Endpoint::Unix(path) => Ok(Self { socket: path.clone(), _tunnel: None }),
            Endpoint::Ssh { destination } => {
                let remote = remote_socket(destination).await?;
                let tunnel = Tunnel::open(destination, &remote).await?;
                Ok(Self { socket: tunnel.local.clone(), _tunnel: Some(tunnel) })
            }
        }
    }

    /// A new connection to the server, for one WebSocket.
    pub async fn stream(&self) -> Result<UnixStream> {
        Ok(UnixStream::connect(&self.socket).await?)
    }
}

#[derive(Deserialize)]
struct ServerStatus {
    endpoint: String,
}

/// Run `rex server status --json` on the remote host and return the path
/// of the server's Unix socket there.
async fn remote_socket(destination: &str) -> Result<String> {
    let candidates: Vec<String> = REMOTE_REX_CANDIDATES
        .iter()
        .map(|c| match c.strip_prefix("$HOME") {
            Some(rest) => format!("\"$HOME\"{}", sh_quote(rest)),
            None => sh_quote(c),
        })
        .collect();
    let script = format!(
        "for r in {}; do if command -v \"$r\" >/dev/null 2>&1; then exec \"$r\" server status --json; fi; done; \
         echo 'rex not found on the remote host (looked on PATH, in ~/.local/bin, /opt/homebrew/bin, /usr/local/bin and Rex.app)' >&2; exit 127",
        candidates.join(" ")
    );
    // The remote login shell may not be POSIX (fish, for example), so hand
    // the script to sh explicitly.
    let remote_cmd = format!("sh -c {}", sh_quote(&script));

    let out = Command::new("ssh")
        .args(SSH_COMMON)
        .args(["-o", "ClearAllForwardings=yes", "-o", "ControlMaster=no", "-o", "ControlPath=none"])
        .args(["--", destination, &remote_cmd])
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| Error::Ssh(format!("running ssh: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Ssh(format!(
            "{destination}: rex server status failed ({}): {}",
            out.status,
            stderr.trim()
        )));
    }
    let status: ServerStatus = serde_json::from_slice(&out.stdout)
        .map_err(|e| Error::Ssh(format!("{destination}: unexpected rex server status output: {e}")))?;
    let Some(path) = status.endpoint.strip_prefix("unix://") else {
        return Err(Error::Ssh(format!("{destination}: server endpoint {} is not a Unix socket", status.endpoint)));
    };
    Ok(percent_decode_str(path).decode_utf8_lossy().into_owned())
}

struct Tunnel {
    _child: Child,
    local: PathBuf,
}

impl Tunnel {
    async fn open(destination: &str, remote: &str) -> Result<Self> {
        let local = local_socket_path()?;
        let forward = format!("{}:{}", local.display(), remote);
        let mut child = Command::new("ssh")
            .args(SSH_COMMON)
            .args([
                "-N",
                "-o", "ExitOnForwardFailure=yes",
                "-o", "StreamLocalBindUnlink=yes",
                "-o", "StreamLocalBindMask=0177",
                "-o", "ControlMaster=no",
                "-o", "ControlPath=none",
                "-L", &forward,
                "--", destination,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| Error::Ssh(format!("running ssh: {e}")))?;

        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = child.try_wait()? {
                let mut stderr = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = e.read_to_string(&mut stderr).await;
                }
                return Err(Error::Ssh(format!("{destination}: tunnel exited ({status}): {}", stderr.trim())));
            }
            if is_socket(&local) && UnixStream::connect(&local).await.is_ok() {
                // Don't let a full stderr pipe ever block ssh.
                if let Some(mut e) = child.stderr.take() {
                    tokio::spawn(async move {
                        let mut buf = String::new();
                        let _ = e.read_to_string(&mut buf).await;
                        if !buf.trim().is_empty() {
                            tracing::debug!("ssh tunnel: {}", buf.trim());
                        }
                    });
                }
                return Ok(Self { _child: child, local });
            }
            if Instant::now() > deadline {
                return Err(Error::Ssh(format!("{destination}: tunnel not ready after 15s")));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
}

impl Drop for Tunnel {
    fn drop(&mut self) {
        // kill_on_drop ends ssh; the socket file is ours to remove.
        let _ = std::fs::remove_file(&self.local);
    }
}

fn is_socket(p: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata(p).map(|m| m.file_type().is_socket()).unwrap_or(false)
}

fn local_socket_path() -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let base = match std::env::var_os("XDG_RUNTIME_DIR") {
        Some(d) => PathBuf::from(d).join("rexc"),
        None => std::env::temp_dir().join(format!("rexc-{}", std::env::var("USER").unwrap_or_default())),
    };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&base)?;
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(base.join(format!("{}-{n}.sock", std::process::id())))
}

/// Quote for a POSIX shell.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_endpoints() {
        assert_eq!(
            Endpoint::parse("build-box").unwrap(),
            Endpoint::Ssh { destination: "build-box".into() }
        );
        assert_eq!(
            Endpoint::parse("unix:///Users/alice/Library/Application%20Support/rex/server.sock").unwrap(),
            Endpoint::Unix("/Users/alice/Library/Application Support/rex/server.sock".into())
        );
        assert!(Endpoint::parse("-oProxyCommand=x").is_err());
        assert!(Endpoint::parse("https://rex.example.ts.net").is_err());
    }

    #[test]
    fn quotes_for_sh() {
        assert_eq!(sh_quote("a b"), "'a b'");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }
}
