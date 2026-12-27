//! A server on 127.0.0.1 that counts whole requests and can break its answers
//! in ways an HTTP mock can't.
#![allow(dead_code)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const UNCLEAR: &str = "This write may have gone through, so the record may already exist. \
     Check before you send it again.";
pub const UNCLEAR_KEYED: &str = "This write may have gone through, so the record may already \
     exist. Check before you send it again. Then use a new Idempotency-Key: the old one can \
     return this error again for 24 hours.";
pub const MARKED: &str = r#"{"truto_write_result":"unclear"}"#;

/// What the server does once it has a whole request.
#[derive(Clone, Copy, Debug)]
pub enum Step {
    /// Answer with a status and a JSON body.
    Answer(u16, &'static str),
    /// Answer with a status, a header line and a JSON body.
    Header(u16, &'static str, &'static str),
    /// Answer 200 with an HTML page.
    Html,
    /// Close the connection without an answer.
    HangUp,
    /// Send the status and a part of the body, then close the connection.
    BreakOff(u16),
    /// Never answer.
    Silent,
}

pub struct Server {
    pub uri: String,
    requests: Arc<AtomicUsize>,
}

impl Server {
    /// Take the steps in order, one for each request. The last one repeats.
    pub async fn start(steps: &[Step]) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(AtomicUsize::new(0));
        let (steps, count) = (steps.to_vec(), requests.clone());
        tokio::spawn(async move {
            let mut silent = Vec::new();
            loop {
                let (mut conn, _) = listener.accept().await.unwrap();
                if !read_request(&mut conn).await {
                    continue;
                }
                let n = count.fetch_add(1, Ordering::SeqCst);
                let answer = match steps[n.min(steps.len() - 1)] {
                    Step::Answer(status, body) => answer(status, "", body, body.len()),
                    Step::Header(status, header, body) => {
                        answer(status, &format!("{header}\r\n"), body, body.len())
                    }
                    Step::Html => "HTTP/1.1 200 X\r\nContent-Type: text/html\r\n\
                                   Content-Length: 4\r\nConnection: close\r\n\r\n<p/>"
                        .to_string(),
                    Step::HangUp => String::new(),
                    Step::BreakOff(status) => answer(status, "", "{", 100),
                    Step::Silent => {
                        silent.push(conn);
                        continue;
                    }
                };
                let _ = conn.write_all(answer.as_bytes()).await;
                let _ = conn.shutdown().await;
            }
        });
        Self { uri, requests }
    }

    pub fn requests(&self) -> usize {
        self.requests.load(Ordering::SeqCst)
    }

    pub fn client(&self) -> truto::Client {
        client(&self.uri)
    }
}

pub fn client(uri: &str) -> truto::Client {
    truto::Client::builder()
        .token("test-token")
        .base_url(uri)
        .build()
        .unwrap()
}

/// An address where nothing listens.
pub async fn closed_uri() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    format!("http://{}", listener.local_addr().unwrap())
}

fn answer(status: u16, headers: &str, body: &str, length: usize) -> String {
    format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n{headers}\
         Content-Length: {length}\r\nConnection: close\r\n\r\n{body}"
    )
}

/// Read one request to its end. `false` when none came.
async fn read_request(conn: &mut TcpStream) -> bool {
    let mut data = Vec::new();
    let mut buf = [0; 4096];
    loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map_or(0, |v| v.trim().parse::<usize>().unwrap());
            if data.len() >= end + 4 + length {
                return true;
            }
        }
        match conn.read(&mut buf).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => data.extend_from_slice(&buf[..n]),
        }
    }
}
