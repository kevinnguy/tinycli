//! The client/server protocol: one JSON request per connection, NDJSON
//! token events back. The client sends the request, shuts down its write
//! side, and reads events until `done` (or the connection closes).

use crate::task::{GenParams, Prepared};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;

/// What the client sends: the task's prompt plus its sampling params.
#[derive(Debug, Serialize, Deserialize)]
pub struct GenerateRequest {
    pub system: Option<String>,
    pub prompt: String,
    pub params: GenParams,
}

impl From<&Prepared> for GenerateRequest {
    fn from(p: &Prepared) -> Self {
        Self {
            system: p.system.clone(),
            prompt: p.prompt.clone(),
            params: p.params,
        }
    }
}

/// One line of the server's response stream.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum StreamEvent {
    #[serde(rename = "token")]
    Token { text: String },
    #[serde(rename = "done")]
    Done { tokens: u32, elapsed_ms: u64 },
    #[serde(rename = "error")]
    Error { message: String },
}

/// Send one generation request to the server and collect the streamed
/// tokens into a single string.
pub fn generate(socket: &Path, prepared: &Prepared) -> Result<String> {
    let mut stream = UnixStream::connect(socket)
        .with_context(|| format!("cannot connect to server at {}", socket.display()))?;
    let req = GenerateRequest::from(prepared);
    let mut json = serde_json::to_string(&req)?;
    json.push('\n');
    stream.write_all(json.as_bytes())?;
    stream.shutdown(std::net::Shutdown::Write)?;

    let mut reader = BufReader::new(stream);
    let mut out = String::new();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let event: StreamEvent = serde_json::from_str(line.trim())
            .with_context(|| format!("bad event from server: {line}"))?;
        match event {
            StreamEvent::Token { text } => out.push_str(&text),
            StreamEvent::Done { .. } => break,
            StreamEvent::Error { message } => anyhow::bail!("server error: {message}"),
        }
    }
    if out.is_empty() {
        anyhow::bail!("server returned no content");
    }
    Ok(out)
}
