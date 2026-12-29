//! A dashboard that runs beside a test, and what it answers.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, Stdio};

use anyhow::{Context, Result};

use crate::running::Running;

/// Stops when it is dropped.
#[derive(Debug)]
pub struct Dashboard {
    address: String,
    _running: Running,
}

impl Dashboard {
    /// Starts `workctl dashboard` on a port that is free. `workctl` is the command without arguments.
    pub fn start(mut workctl: Command) -> Result<Self> {
        let mut running = Running(
            workctl
                .args(["dashboard", "--bind", "127.0.0.1:0"])
                .stdout(Stdio::piped())
                .spawn()?,
        );
        let mut line = String::new();
        BufReader::new(running.0.stdout.take().context("stdout")?).read_line(&mut line)?;
        let address = line.trim().rsplit("//").next().context("address")?;
        Ok(Self {
            address: address.to_owned(),
            _running: running,
        })
    }

    /// Returns everything that it sends: the status line, the headers and the body.
    pub fn reply(&self, path: &str) -> Result<String> {
        let mut stream = TcpStream::connect(&self.address)?;
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.address
        )?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        Ok(reply)
    }
}
