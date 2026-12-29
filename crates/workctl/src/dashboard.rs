//! Local read-only supervisor view of the shared queue.

use std::net::{SocketAddr, TcpListener};
use std::path::PathBuf;

use anyhow::{Result, ensure};

use crate::output::{complain, say};

pub(super) mod data;
pub(super) mod server;
#[cfg(test)]
mod tests;

#[derive(Debug, clap::Args)]
pub(super) struct DashboardArgs {
    /// Local address for the embedded dashboard.
    #[arg(long, default_value = "127.0.0.1:4317")]
    bind: SocketAddr,
}

#[derive(Debug)]
pub(super) struct DashboardContext {
    pub common_dir: PathBuf,
    pub repository: PathBuf,
}

/// Runs `workctl dashboard`.
// @spec WCTL-DASH-002
pub(super) fn run(args: &DashboardArgs) -> Result<()> {
    let bind = args.bind;
    ensure!(bind.ip().is_loopback(), "dashboard must bind to loopback");
    let context = DashboardContext {
        common_dir: crate::git::git_common_dir()?,
        repository: crate::git::repo_root()?,
    };
    let listener = TcpListener::bind(bind)?;
    let local = listener.local_addr()?;
    say!("workctl dashboard http://{local}")?;
    for connection in listener.incoming() {
        match connection {
            Ok(stream) => {
                if let Err(error) = server::serve_connection(stream, local, &context) {
                    complain!("dashboard request failed: {error}");
                }
            }
            Err(error) => complain!("dashboard connection error: {error}"),
        }
    }
    Ok(())
}
