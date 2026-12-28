use std::fs::{OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{DashboardContext, data};
use crate::checkout::observe;
use crate::db::{TaskRecord, now_epoch_secs, open_db_readonly};
use crate::rules;

pub(super) struct Response {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

impl Response {
    fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: value.to_string().into_bytes(),
        }
    }
}

fn error(status: u16, message: &str) -> Response {
    Response::json(status, &json!({"error":message}))
}

// @spec WCTL-DASH-002
pub(super) fn dispatch(
    method: &str,
    target: &str,
    host: &str,
    origin: Option<&str>,
    local: SocketAddr,
    context: &DashboardContext,
) -> Response {
    if !local.ip().is_loopback() || !local_authority(host, local.port()) {
        return error(403, "A local Host header is required");
    }
    if origin.is_some_and(|value| {
        !value
            .strip_prefix("http://")
            .is_some_and(|authority| local_authority(authority, local.port()))
    }) {
        return error(403, "A local origin is required");
    }
    if method != "GET" {
        return error(405, "Only GET is supported");
    }
    match target {
        "/favicon.svg" => asset("image/svg+xml", include_bytes!("assets/favicon.svg")),
        "/" | "/?demo" => asset(
            "text/html; charset=utf-8",
            include_bytes!("assets/index.html"),
        ),
        "/style.css" => asset(
            "text/css; charset=utf-8",
            include_bytes!("assets/style.css"),
        ),
        "/app.js" => asset(
            "text/javascript; charset=utf-8",
            include_bytes!("assets/app.js"),
        ),
        "/tokens.css" => asset(
            "text/css; charset=utf-8",
            include_bytes!("assets/tokens.css"),
        ),
        "/flow.js" => asset(
            "text/javascript; charset=utf-8",
            include_bytes!("assets/flow.js"),
        ),
        "/demo.js" => asset(
            "text/javascript; charset=utf-8",
            include_bytes!("assets/demo.js"),
        ),
        "/flow.css" => asset("text/css; charset=utf-8", include_bytes!("assets/flow.css")),
        "/fonts/azeret-mono-latin-600-normal.woff2" => asset(
            "font/woff2",
            include_bytes!("assets/fonts/azeret-mono-latin-600-normal.woff2"),
        ),
        "/fonts/azeret-mono-latin-700-normal.woff2" => asset(
            "font/woff2",
            include_bytes!("assets/fonts/azeret-mono-latin-700-normal.woff2"),
        ),
        "/fonts/barlow-condensed-latin-700-normal.woff2" => asset(
            "font/woff2",
            include_bytes!("assets/fonts/barlow-condensed-latin-700-normal.woff2"),
        ),
        "/fonts/barlow-condensed-latin-800-normal.woff2" => asset(
            "font/woff2",
            include_bytes!("assets/fonts/barlow-condensed-latin-800-normal.woff2"),
        ),
        "/fonts/instrument-sans-latin-400-normal.woff2" => asset(
            "font/woff2",
            include_bytes!("assets/fonts/instrument-sans-latin-400-normal.woff2"),
        ),
        "/fonts/instrument-sans-latin-600-normal.woff2" => asset(
            "font/woff2",
            include_bytes!("assets/fonts/instrument-sans-latin-600-normal.woff2"),
        ),
        "/api/state" => api(context, None),
        path if path.starts_with("/api/tasks/") => match decode_id(&path["/api/tasks/".len()..]) {
            Some(id) => api(context, Some(&id)),
            None => error(400, "Invalid task identifier"),
        },
        _ => error(404, "Route not found"),
    }
}

fn asset(content_type: &'static str, body: &[u8]) -> Response {
    Response {
        status: 200,
        content_type,
        body: body.to_vec(),
    }
}

fn local_authority(authority: &str, port: u16) -> bool {
    let Some((host, provided)) = authority.rsplit_once(':') else {
        return false;
    };
    let valid_port = provided.parse::<u16>().is_ok_and(|number| number == port);
    valid_port
        && ["localhost", "127.0.0.1", "[::1]"]
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
}

fn decode_id(path: &str) -> Option<String> {
    if path.is_empty() || path.len() > 2048 {
        return None;
    }
    let mut decoded = Vec::new();
    let mut bytes = path.bytes();
    while let Some(byte) = bytes.next() {
        decoded.push(if byte == b'%' {
            let high = char::from(bytes.next()?).to_digit(16)?;
            let low = char::from(bytes.next()?).to_digit(16)?;
            u8::try_from(high * 16 + low).ok()?
        } else {
            byte
        });
    }
    let id = String::from_utf8(decoded).ok()?;
    (!id.is_empty() && !id.chars().any(char::is_control)).then_some(id)
}

fn api(context: &DashboardContext, id: Option<&str>) -> Response {
    match read_state(context, id) {
        Ok(Some(value)) => Response::json(200, &value),
        Ok(None) => error(404, "Task not found"),
        // Only this computer can ask, and the person needs the reason, such as a ledger that a
        // newer version upgraded.
        Err(why) => error(503, &format!("Task ledger is unavailable: {why:#}")),
    }
}

fn read_state(context: &DashboardContext, id: Option<&str>) -> Result<Option<Value>> {
    let conn = open_db_readonly(&context.common_dir)?.context("missing task ledger")?;
    let now = now_epoch_secs()?;
    let target = rules::target(Some(&conn))?;
    let tip = rules::target_tip(&context.repository, &target)
        .ok()
        .flatten();
    let observe = |tasks: &[TaskRecord]| observe(&context.repository, &conn, tasks, now);
    let value = if let Some(id) = id {
        data::detail_with(&conn, now, id, observe)?
    } else {
        let mut state = data::state_with(&conn, now, observe)?;
        state["repository"] = json!({"name":context.repository.file_name().map(|name|name.to_string_lossy()),"path":context.repository,"target_branch":target.branch,"main_oid":tip});
        state["build_lock"] = json!({"state":build_lock(context)});
        Some(state)
    };
    Ok(value.map(|mut value| {
        if let Some(rows) = value["integrations"].as_array_mut() {
            for row in rows {
                mark_stale(row, tip.as_deref());
            }
        }
        if value["integration"].is_object() {
            mark_stale(&mut value["integration"], tip.as_deref());
        }
        value
    }))
}

fn mark_stale(integration: &mut Value, main: Option<&str>) {
    integration["stale_base"] = json!(
        main.map(|oid| integration["base_oid"] != oid && integration["candidate_oid"] != oid)
    );
}

fn build_lock(context: &DashboardContext) -> &'static str {
    let file = match OpenOptions::new()
        .read(true)
        .write(true)
        .open(context.common_dir.join("workctl-build.lock"))
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return "free",
        Err(_) => return "unknown",
    };
    match file.try_lock() {
        Ok(()) => "free",
        Err(TryLockError::WouldBlock) => "held",
        Err(_) => "unknown",
    }
}

struct Request {
    method: String,
    target: String,
    host: String,
    origin: Option<String>,
}

fn request(stream: &mut TcpStream) -> Result<Request> {
    let started = Instant::now();
    let budget = Duration::from_secs(2);
    let mut bytes = Vec::new();
    let mut chunk = [0; 512];
    loop {
        let remaining = budget
            .checked_sub(started.elapsed())
            .context("HTTP header deadline exceeded")?;
        stream.set_read_timeout(Some(remaining))?;
        let count = stream.read(&mut chunk)?;
        ensure!(count > 0, "incomplete HTTP headers");
        bytes.extend_from_slice(&chunk[..count]);
        ensure!(bytes.len() <= 16_384, "HTTP headers are too large");
        if bytes.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let headers = std::str::from_utf8(&bytes)?
        .split("\r\n\r\n")
        .next()
        .context("missing headers")?;
    let mut lines = headers.split("\r\n");
    let line = lines
        .next()
        .context("missing request")?
        .split_whitespace()
        .collect::<Vec<_>>();
    ensure!(
        line.len() == 3 && matches!(line[2], "HTTP/1.0" | "HTTP/1.1"),
        "invalid HTTP request"
    );
    let mut host = None;
    let mut origin = None;
    for header in lines {
        ensure!(!header.starts_with([' ', '\t']), "invalid folded header");
        let (name, value) = header.split_once(':').context("invalid HTTP header")?;
        match name.to_ascii_lowercase().as_str() {
            "host" => {
                ensure!(host.is_none(), "duplicate Host header");
                host = Some(value.trim().to_owned());
            }
            "origin" => {
                ensure!(origin.is_none(), "duplicate Origin header");
                origin = Some(value.trim().to_owned());
            }
            "transfer-encoding" => anyhow::bail!("request transfer encoding is unsupported"),
            _ => {}
        }
    }
    Ok(Request {
        method: line[0].to_owned(),
        target: line[1].to_owned(),
        host: host.context("missing Host header")?,
        origin,
    })
}

pub(super) fn serve_connection(
    mut stream: TcpStream,
    local: SocketAddr,
    context: &DashboardContext,
) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let response = match request(&mut stream) {
        Ok(request) => dispatch(
            &request.method,
            &request.target,
            &request.host,
            request.origin.as_deref(),
            local,
            context,
        ),
        Err(_) => error(400, "Invalid HTTP request"),
    };
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Service Unavailable",
    };
    write!(
        stream,
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nReferrer-Policy: no-referrer\r\nContent-Security-Policy: default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'\r\n\r\n",
        response.status,
        reason,
        response.content_type,
        response.body.len()
    )?;
    stream.write_all(&response.body)?;
    Ok(())
}
