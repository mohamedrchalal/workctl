//! Local read-only supervisor view of the shared queue.

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;

use anyhow::{Result, ensure};

pub(super) mod data;
pub(super) mod server;
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(super) struct DashboardContext {
    pub common_dir: PathBuf,
    pub repository: PathBuf,
}

// @spec WCTL-DASH-002
pub(super) fn serve(bind: SocketAddr) -> Result<()> {
    ensure!(bind.ip().is_loopback(), "dashboard must bind to loopback");
    let context = DashboardContext {
        common_dir: crate::git::git_common_dir()?,
        repository: crate::git::repo_root()?,
    };
    let listener = TcpListener::bind(bind)?;
    let local = listener.local_addr()?;
    println!("workctl dashboard http://{local}");
    for connection in listener.incoming() {
        match connection {
            Ok(stream) => {
                if let Err(error) = server::serve_connection(stream, local, &context) {
                    eprintln!("dashboard request failed: {error}");
                }
            }
            Err(error) => eprintln!("dashboard connection error: {error}"),
        }
    }
    Ok(())
}
