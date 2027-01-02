// SPDX-FileCopyrightText: 2026 Julian Y. Richard Corbet
// SPDX-License-Identifier: LGPL-3.0-only WITH LGPL-3.0-linking-exception

//! Stands before a server and passes all through, but lets a test step in at a request: change it
//! or its answer, lose either, answer in the server's place, or do something first. What goes wrong
//! between a program and its server is made to happen here.

use crate::stalwart::{Server, Tools, next_port};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

/// What becomes of one request.
pub enum Then {
    Pass,
    /// It is not passed on, and the connection just closes.
    Unsent,
    /// The server does it, and the answer is lost.
    Unanswered,
    /// The server's answer, with its body changed.
    Answered(Box<dyn FnOnce(Vec<u8>) -> Vec<u8>>),
    /// Answered here with this JSON; the server sees nothing.
    Instead(String),
}

/// Sees every request (its first line, and its body, which it may change). While it runs, other
/// requests pass: so it can itself ask the server something through the front.
type Step = Box<dyn FnMut(&str, &mut Vec<u8>) -> Then + Send>;

#[derive(Clone, Default)]
pub struct Front(Arc<Mutex<Option<Step>>>);

/// A throwaway server with a front before it; `jmap` as for [`Server::start`].
pub fn fronted(tools: &Tools, jmap: &str) -> (Server, Front) {
    // held from the first moment, so that nothing else can take the port
    let (listener, port) = loop {
        let port = next_port();
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", port)) {
            break (listener, port);
        }
    };
    let server = Server::start_behind(tools, jmap, Some(port));
    let (front, to) = (Front::default(), server.port);
    let seen = front.clone();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let front = seen.clone();
            // a connection that fails shows in the test that made it
            std::thread::spawn(move || front.pass(client, to));
        }
    });
    (server, front)
}

/// `body` with every `from` made `to`.
pub fn replaced(body: &[u8], from: &str, to: &str) -> Vec<u8> {
    let (from, to) = (from.as_bytes(), to.as_bytes());
    let mut out = Vec::new();
    let mut at = 0;
    while at < body.len() {
        if body[at..].starts_with(from) {
            out.extend_from_slice(to);
            at += from.len();
        } else {
            out.push(body[at]);
            at += 1;
        }
    }
    out
}

impl Front {
    pub fn on(&self, step: impl FnMut(&str, &mut Vec<u8>) -> Then + Send + 'static) {
        *self.0.lock().unwrap() = Some(Box::new(step));
    }

    pub fn off(&self) {
        *self.0.lock().unwrap() = None;
    }

    /// One request and its answer.
    fn pass(&self, mut client: TcpStream, server: u16) -> std::io::Result<()> {
        let mut from = BufReader::new(client.try_clone()?);
        let (line, head, mut body) = message(&mut from)?;
        let taken = self.0.lock().unwrap().take();
        let then = match taken {
            Some(mut step) => {
                let then = step(&line, &mut body);
                self.0.lock().unwrap().get_or_insert(step);
                then
            }
            None => Then::Pass,
        };
        let mut unanswered = false;
        let change = match then {
            Then::Unsent => return Ok(()),
            Then::Instead(json) => {
                let head = "Content-Type: application/json\r\n";
                return write(&mut client, "HTTP/1.1 200 OK\r\n", head, json.as_bytes());
            }
            Then::Pass => None,
            Then::Unanswered => {
                unanswered = true;
                None
            }
            Then::Answered(change) => Some(change),
        };
        let mut to = TcpStream::connect(("127.0.0.1", server))?;
        write(&mut to, &line, &head, &body)?;
        let (line, head, mut body) = message(&mut BufReader::new(to))?;
        if unanswered {
            return Ok(());
        }
        if let Some(change) = change {
            body = change(body);
        }
        write(&mut client, &line, &head, &body)
    }
}

/// Reads one HTTP message: its first line, its headers without those that say how it is sent,
/// and its body.
fn message(from: &mut impl BufRead) -> std::io::Result<(String, String, Vec<u8>)> {
    let mut first = String::new();
    from.read_line(&mut first)?;
    let (mut head, mut length, mut chunked) = (String::new(), None, false);
    loop {
        let mut line = String::new();
        if from.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(n) = lower.strip_prefix("content-length:") {
            length = n.trim().parse::<usize>().ok();
        } else if lower.starts_with("transfer-encoding:") {
            chunked = true;
        } else if !lower.starts_with("connection:") && !lower.starts_with("accept-encoding:") {
            head.push_str(&line);
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            let mut size = String::new();
            from.read_line(&mut size)?;
            let size = size.trim().split(';').next().unwrap_or_default();
            let size = usize::from_str_radix(size, 16).unwrap_or(0);
            let mut chunk = vec![0; size + 2];
            from.read_exact(&mut chunk)?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    } else if let Some(length) = length {
        body = vec![0; length];
        from.read_exact(&mut body)?;
    } else if first.starts_with("HTTP/") {
        from.read_to_end(&mut body)?;
    }
    Ok((first, head, body))
}

/// Sends one, as the only one of its connection.
fn write(to: &mut TcpStream, first: &str, head: &str, body: &[u8]) -> std::io::Result<()> {
    let length = body.len();
    let head = format!("{first}{head}Content-Length: {length}\r\nConnection: close\r\n\r\n");
    to.write_all(head.as_bytes())?;
    to.write_all(body)
}
