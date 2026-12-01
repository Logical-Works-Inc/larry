//! Minimal HTTP/1.1 framing for the mock model endpoint: length-delimited
//! bodies only, every read bounded. Test support, never linked into a shipped
//! binary (INVARIANTS: test doubles never ship).

use std::io::Read;

/// Largest request head (request line plus headers) the mock will buffer.
const MAX_HEAD_BYTES: usize = 16_384;

/// One parsed request.
#[derive(Debug)]
pub(crate) struct Request {
    /// The request method, as sent.
    pub(crate) method: String,
    /// The request target, as sent.
    pub(crate) path: String,
    /// The `Authorization` header value, when one was sent.
    pub(crate) authorization: Option<String>,
    /// The `x-api-key` header value, when one was sent.
    pub(crate) api_key: Option<String>,
    /// The value of every `User-Agent` header sent, in order: a client names itself once.
    pub(crate) user_agents: Vec<String>,
    /// The body, at most the configured cap.
    pub(crate) body: Vec<u8>,
}

/// Why a request was refused before it reached routing.
#[derive(Debug, lgwks_macros::Error)]
pub(crate) enum Refusal {
    /// The peer closed before sending a byte.
    #[error("the peer closed before sending a byte")]
    Closed,
    /// The head was unreadable, oversized or not HTTP.
    #[error("malformed request head")]
    Head,
    /// The head was not UTF-8.
    #[error("request head is not UTF-8: {0}")]
    Text(#[source] std::str::Utf8Error),
    /// The `Content-Length` was not a number.
    #[error("Content-Length is not a number: {0}")]
    Length(#[source] std::num::ParseIntError),
    /// A body without a `Content-Length` (or with chunked framing).
    #[error("Content-Length is required")]
    LengthRequired,
    /// The declared body exceeds the cap; nothing past the head was read.
    #[error("declared body of {declared} bytes")]
    TooLarge {
        /// The `Content-Length` the client declared.
        declared: usize,
    },
    /// The socket failed or the client stalled past the read timeout.
    #[error("socket: {0}")]
    Io(#[source] std::io::Error),
}

/// Read one request from `stream`, never buffering more than the head limit
/// plus `max_body` bytes.
pub(crate) fn read_request(stream: &mut impl Read, max_body: usize) -> Result<Request, Refusal> {
    let mut head: Vec<u8> = Vec::with_capacity(512);
    let mut byte = [0_u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD_BYTES {
            return Err(Refusal::Head);
        }
        match stream.read(&mut byte) {
            Ok(0) if head.is_empty() => return Err(Refusal::Closed),
            Ok(0) => return Err(Refusal::Head),
            Ok(_) => head.extend_from_slice(&byte),
            Err(cause) => return Err(Refusal::Io(cause)),
        }
    }
    let text = std::str::from_utf8(&head).map_err(Refusal::Text)?;
    let mut lines = text.split("\r\n");
    let mut request_line = lines.next().ok_or(Refusal::Head)?.split_whitespace();
    let method = String::from(request_line.next().ok_or(Refusal::Head)?);
    let path = String::from(request_line.next().ok_or(Refusal::Head)?);
    if !request_line
        .next()
        .is_some_and(|version| version.starts_with("HTTP/"))
    {
        return Err(Refusal::Head);
    }
    let mut declared: Option<usize> = None;
    let mut authorization: Option<String> = None;
    let mut api_key: Option<String> = None;
    let mut user_agents: Vec<String> = Vec::new();
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("authorization") {
            authorization = Some(String::from(value.trim()));
        }
        if name.trim().eq_ignore_ascii_case("x-api-key") {
            api_key = Some(String::from(value.trim()));
        }
        if name.trim().eq_ignore_ascii_case("user-agent") {
            user_agents.push(String::from(value.trim()));
        }
        if name.trim().eq_ignore_ascii_case("transfer-encoding") {
            return Err(Refusal::LengthRequired);
        }
        if name.trim().eq_ignore_ascii_case("content-length") {
            declared = Some(value.trim().parse().map_err(Refusal::Length)?);
        }
    }
    let length = match declared {
        Some(length) => length,
        None if method.eq_ignore_ascii_case("POST") => return Err(Refusal::LengthRequired),
        None => 0,
    };
    if length > max_body {
        return Err(Refusal::TooLarge { declared: length });
    }
    let mut body = vec![0_u8; length];
    stream.read_exact(&mut body).map_err(Refusal::Io)?;
    Ok(Request {
        method,
        path,
        authorization,
        api_key,
        user_agents,
        body,
    })
}

/// The reason phrase for the statuses the mock emits.
fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        411 => "Length Required",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Unknown",
    }
}

/// Render a response whose head declares `declared_len` body bytes and whose
/// body carries `body`: a `body` shorter than `declared_len` is a truncation.
/// `close` says the connection ends with this response.
pub(crate) fn render(
    status: u16,
    headers: &[(&'static str, String)],
    body: &[u8],
    declared_len: usize,
    close: bool,
) -> Vec<u8> {
    let mut lines = vec![format!("HTTP/1.1 {status} {}", reason(status))];
    // A caller that names its own type, as a streamed answer does (larry#508), keeps it.
    if !headers
        .iter()
        .any(|header| header.0.eq_ignore_ascii_case("content-type"))
    {
        lines.push(String::from("Content-Type: application/json"));
    }
    lines.push(format!("Content-Length: {declared_len}"));
    if close {
        lines.push(String::from("Connection: close"));
    }
    lines.extend(
        headers
            .iter()
            .map(|header| format!("{}: {}", header.0, header.1)),
    );
    let mut out = lines.join("\r\n").into_bytes();
    out.extend_from_slice(b"\r\n\r\n");
    out.extend_from_slice(body);
    out
}
