//! Network client for host applications: submits signed AVM external messages
//! to a Block Keeper through `POST /v2/avm/messages` and reads their ingress
//! status through `GET /v2/avm/messages/{message_hash}`.
//!
//! The client takes the message bytes and their hash as the caller built them
//! and reads no node state. The transport is plain HTTP/1.1 over `std::net`. A
//! caller without a direct network, or with TLS in front of the node, supplies
//! the connection to each origin itself ([`submit_external_through`]).

use std::io::Read;
use std::io::Write;
use std::net::TcpStream;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use serde_json::json;
use serde_json::Value;

const POLL_INTERVAL: Duration = Duration::from_millis(500);
/// How long after `expire_at` the status is still read: the node drops an
/// expired message from its queue only on the next push into the same thread,
/// so its status can stay `queued` past `expire_at`.
const EXPIRY_MARGIN_SECONDS: u32 = 10;
const IO_TIMEOUT: Duration = Duration::from_secs(15);
/// Errors whose `error.data.producers` name the node to resend to.
const REDIRECTS: [&str; 3] = ["WRONG_PRODUCER", "NOT_BLOCK_PRODUCER", "THREAD_MISMATCH"];

/// A blocking byte stream to one node origin, opened by the caller.
pub trait Connection: Read + Write {
    /// Apply `timeout` to both reads and writes, including the underlying I/O
    /// of any TLS handshake. Return an error if either timeout cannot be set.
    fn set_io_timeout(&mut self, timeout: Duration) -> std::io::Result<()>;
}

impl Connection for TcpStream {
    fn set_io_timeout(&mut self, timeout: Duration) -> std::io::Result<()> {
        self.set_read_timeout(Some(timeout))?;
        self.set_write_timeout(Some(timeout))
    }
}

/// Opens a connection to `scheme://host:port` by the supplied deadline.
/// The deadline covers name resolution, dialing, and TLS I/O, including an
/// eager handshake. The connector and returned stream must honor it. A producer
/// named without a scheme inherits it from the redirected request. An HTTPS
/// request can only be redirected to another HTTPS origin.
pub type Connect<'a> = dyn FnMut(&str, Instant) -> std::io::Result<Box<dyn Connection>> + 'a;

/// Sends `message` and waits for its outcome: POST it,
/// poll its status while it is `queued`, and resend it to the producer that an
/// error names (`WRONG_PRODUCER`, `NOT_BLOCK_PRODUCER`, `THREAD_MISMATCH`;
/// its nonce was not spent). Every wait ends at `expire_at`, and the status
/// reads [`EXPIRY_MARGIN_SECONDS`] later; a message still queued then is
/// `not_final`. A `bm_auth_token` (base64, from [`bm_token`]) travels with the
/// message for BM attribution.
pub fn submit_external(
    endpoint: &str,
    token: Option<&str>,
    bm_auth_token: Option<&str>,
    message: &[u8],
    message_hash: [u8; 32],
    expire_at: u32,
) -> Result<Value, String> {
    submit(None, endpoint, token, bm_auth_token, message, message_hash, expire_at)
}

/// [`submit_external`] over the connections that `connect` opens to
/// `http://` or `https://` origins. The caller authenticates each HTTPS peer.
/// An optional `bm_auth_token` travels with the original message on every POST.
///
/// The connector receives a 15-second deadline for each exchange. The SDK
/// applies the remaining time to reads and writes via [`Connection::set_io_timeout`].
/// A timed-out exchange returns a transport error with the native outcome
/// unknown. Only a producer redirect can cause the original message to be resent.
pub fn submit_external_through(
    connect: &mut Connect,
    endpoint: &str,
    token: Option<&str>,
    bm_auth_token: Option<&str>,
    message: &[u8],
    message_hash: [u8; 32],
    expire_at: u32,
) -> Result<Value, String> {
    submit(Some(connect), endpoint, token, bm_auth_token, message, message_hash, expire_at)
}

fn submit(
    mut connect: Option<&mut Connect>,
    endpoint: &str,
    token: Option<&str>,
    bm_auth_token: Option<&str>,
    message: &[u8],
    message_hash: [u8; 32],
    expire_at: u32,
) -> Result<Value, String> {
    let mut exchange = |method: &str, url: &str, body: Option<&[u8]>| {
        exchange_until(connect.as_deref_mut(), method, url, token, body)
    };
    let message_hash = hex(&message_hash);
    let mut item = json!({ "id": "avm-local-stand", "body": base64(message) });
    if let Some(bm_auth_token) = bm_auth_token {
        item["bm_auth_token"] = json!(bm_auth_token);
    }
    let request = json!([item]).to_string();
    let mut url = format!("{}/v2/avm/messages", endpoint.trim_end_matches('/'));
    let (mut posts, mut polls) = (0_u32, 0_u32);
    loop {
        let post = exchange("POST", &url, Some(request.as_bytes()))?;
        posts += 1;
        let mut outcome = post.clone();
        if response_error(&post).is_none() {
            let queued_as = post["body"]["result"]["message_hash"].as_str();
            if queued_as != Some(message_hash.as_str()) {
                return Err(format!("the node queued another message hash: {queued_as:?}"));
            }
            let status_url = format!("{url}/{message_hash}");
            loop {
                outcome = exchange("GET", &status_url, None)?;
                polls += 1;
                if outcome["body"]["result"]["status"] != "queued"
                    || now() >= expire_at.saturating_add(EXPIRY_MARGIN_SECONDS)
                {
                    break;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
        }
        let error = response_error(&outcome);
        match error.as_ref().and_then(|error| redirect(error, scheme(&url))) {
            Some(target) if now() < expire_at => {
                if scheme(&url) == "https" && !target.starts_with("https://") {
                    return Err(format!("{url}: producer redirect requires HTTPS"));
                }
                url = target;
                std::thread::sleep(POLL_INTERVAL);
            }
            _ => {
                let status = match (&error, response_error(&post)) {
                    (_, Some(_)) => "refused",
                    (Some(_), None) => "failed",
                    (None, None) => match outcome["body"]["result"]["status"].as_str() {
                        Some("queued") => "not_final",
                        status => status.unwrap_or(""),
                    },
                };
                return Ok(json!({
                    "message_hash": message_hash,
                    "status": status,
                    "error": error,
                    "http_status": outcome["http_status"],
                    "url": url,
                    "posts": posts,
                    "polls": polls,
                }));
            }
        }
    }
}

/// One status read of a message this node queued.
pub fn message_status(
    endpoint: &str,
    token: Option<&str>,
    message_hash: [u8; 32],
) -> Result<Value, String> {
    read_message_status(None, endpoint, token, message_hash)
}

/// [`message_status`] over the caller's connection to the node that queued
/// the original message. This reports local ingress status, not finality.
pub fn message_status_through(
    connect: &mut Connect,
    endpoint: &str,
    token: Option<&str>,
    message_hash: [u8; 32],
) -> Result<Value, String> {
    read_message_status(Some(connect), endpoint, token, message_hash)
}

fn read_message_status(
    connect: Option<&mut Connect>,
    endpoint: &str,
    token: Option<&str>,
    message_hash: [u8; 32],
) -> Result<Value, String> {
    let url = format!("{}/v2/avm/messages/{}", endpoint.trim_end_matches('/'), hex(&message_hash));
    let response = exchange_until(connect, "GET", &url, token, None)?;
    let error = response_error(&response);
    let status = if error.is_some() {
        "failed"
    } else {
        response["body"]["result"]["status"].as_str().unwrap_or("")
    };
    Ok(json!({
        "message_hash": hex(&message_hash),
        "status": status,
        "error": error,
        "http_status": response["http_status"],
        "url": url,
    }))
}

/// The current BM attribution token of the Block Manager at `bm_endpoint`
/// (`GET /v2/avm/bm_token`), as the base64 text that
/// `POST /v2/avm/messages` takes in `bm_auth_token`. The client sends it as
/// the Block Manager gave it; the node checks it.
pub fn bm_token(bm_endpoint: &str) -> Result<String, String> {
    let url = format!("{}/v2/avm/bm_token", bm_endpoint.trim_end_matches('/'));
    let response = exchange("GET", &url, None, None)?;
    match (response["http_status"].as_u64(), response["body"]["bm_auth_token"].as_str()) {
        (Some(200), Some(token)) => Ok(token.to_owned()),
        _ => Err(format!("GET {url}: no BM token: {response}")),
    }
}

/// One HTTP/1.1 request; an HTTP error status is a response too. The record
/// has `http_status` and the JSON `body` (or
/// its text when it is not JSON).
fn exchange(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&[u8]>,
) -> Result<Value, String> {
    exchange_until(None, method, url, token, body)
}

enum ExchangeStream {
    Tcp(TcpStream),
    Supplied(Box<dyn Connection>),
}

impl ExchangeStream {
    fn stream(&mut self) -> &mut dyn Connection {
        match self {
            Self::Tcp(stream) => stream,
            Self::Supplied(stream) => stream.as_mut(),
        }
    }

    fn set_timeout(
        &mut self,
        timeout: Duration,
        set_tcp_timeout: fn(&TcpStream, Option<Duration>) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        match self {
            Self::Tcp(stream) => set_tcp_timeout(stream, Some(timeout)),
            // A TLS read or write can use both directions of the underlying stream.
            Self::Supplied(stream) => stream.set_io_timeout(timeout),
        }
    }
}

/// A caller's connection has a deadline of [`IO_TIMEOUT`]. The deadline bounds
/// connection setup, writes, reads, and receipt of the complete response.
fn exchange_until(
    connect: Option<&mut Connect>,
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&[u8]>,
) -> Result<Value, String> {
    let failed = |error: &dyn std::fmt::Display| format!("{method} {url}: {error}");
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("http://") {
        ("http", rest)
    } else if connect.is_some() {
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| format!("{url}: only http:// and https:// are supported"))?;
        ("https", rest)
    } else {
        return Err(format!("{url}: only http:// is supported"));
    };
    let (authority, path) = match rest.find('/') {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, "/"),
    };
    let (mut connection, deadline) = if let Some(connect) = connect {
        let deadline = Instant::now() + IO_TIMEOUT;
        let stream = connect(&format!("{scheme}://{authority}"), deadline)
            .map_err(|error| failed(&error))?;
        (ExchangeStream::Supplied(stream), Some(deadline))
    } else {
        let stream = TcpStream::connect(authority).map_err(|error| failed(&error))?;
        (ExchangeStream::Tcp(stream), None)
    };
    let timeout = || match deadline {
        None => Ok(IO_TIMEOUT),
        Some(deadline) => deadline
            .checked_duration_since(Instant::now())
            .filter(|rest| !rest.is_zero())
            .ok_or_else(|| failed(&"the read deadline passed")),
    };
    connection.stream().set_io_timeout(timeout()?).map_err(|error| failed(&error))?;
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
    let body = body.unwrap_or_default();
    if method == "POST" {
        request.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            body.len()
        ));
    }
    request.push_str("\r\n");
    let mut response = Vec::new();
    if deadline.is_none() {
        let stream = connection.stream();
        stream
            .write_all(request.as_bytes())
            .and_then(|()| stream.write_all(body))
            .map_err(|error| failed(&error))?;
    } else {
        for mut remaining in [request.as_bytes(), body] {
            while !remaining.is_empty() {
                connection
                    .set_timeout(timeout()?, TcpStream::set_write_timeout)
                    .map_err(|error| failed(&error))?;
                match connection.stream().write(remaining) {
                    Ok(0) => return Err(failed(&"the connection closed during the write")),
                    Ok(written) => remaining = &remaining[written..],
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(failed(&error)),
                }
            }
        }
    }
    if deadline.is_none() {
        connection.stream().read_to_end(&mut response).map_err(|error| failed(&error))?;
    } else {
        let mut chunk = [0_u8; 8192];
        loop {
            connection
                .set_timeout(timeout()?, TcpStream::set_read_timeout)
                .map_err(|error| failed(&error))?;
            match connection.stream().read(&mut chunk).map_err(|error| failed(&error))? {
                0 => break,
                read => response.extend_from_slice(&chunk[..read]),
            }
        }
    }
    if deadline.is_some_and(|deadline| Instant::now() > deadline) {
        return Err(failed(&"the read deadline passed"));
    }
    let (status, body) = parse_response(&response).map_err(|error| failed(&error))?;
    let text = String::from_utf8_lossy(&body).into_owned();
    let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok(json!({ "http_status": status, "body": body }))
}

fn parse_response(response: &[u8]) -> Result<(u16, Vec<u8>), String> {
    let end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or("incomplete HTTP response")?;
    let head = String::from_utf8_lossy(&response[..end]);
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .and_then(|code| code.parse().ok())
        .ok_or("invalid HTTP status line")?;
    let chunked = lines.any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        })
    });
    let mut body = &response[end + 4..];
    if !chunked {
        return Ok((status, body.to_vec()));
    }
    let mut decoded = Vec::new();
    loop {
        let line_end =
            body.windows(2).position(|window| window == b"\r\n").ok_or("invalid HTTP chunk")?;
        let size = String::from_utf8_lossy(&body[..line_end]);
        let size = usize::from_str_radix(size.split(';').next().unwrap_or("").trim(), 16)
            .map_err(|_| "invalid HTTP chunk size")?;
        body = &body[line_end + 2..];
        if size == 0 {
            return Ok((status, decoded));
        }
        decoded.extend_from_slice(body.get(..size).ok_or("truncated HTTP chunk")?);
        body = body.get(size + 2..).ok_or("truncated HTTP chunk")?;
    }
}

/// The response's error; a response without a result is an error too.
fn response_error(exchange: &Value) -> Option<Value> {
    let body = &exchange["body"];
    if body["error"].is_object() {
        return Some(body["error"].clone());
    }
    if exchange["http_status"] == 200 && body["result"].is_object() {
        return None;
    }
    Some(json!({
        "code": format!("HTTP {}", exchange["http_status"]),
        "message": body.to_string().chars().take(500).collect::<String>(),
    }))
}

/// `https` for an `https://` URL, else `http`.
fn scheme(url: &str) -> &'static str {
    if url.starts_with("https://") {
        "https"
    } else {
        "http"
    }
}

fn redirect(error: &Value, scheme: &str) -> Option<String> {
    let code = error["code"].as_str()?;
    let producer = error["data"]["producers"].get(0)?.as_str()?;
    REDIRECTS.contains(&code).then(|| {
        let base = if producer.contains("://") {
            producer.to_owned()
        } else {
            format!("{scheme}://{producer}")
        };
        format!("{base}/v2/avm/messages")
    })
}

fn now() -> u32 {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
    u32::try_from(seconds).unwrap_or(u32::MAX)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let word = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for index in 0..4 {
            if index <= chunk.len() {
                text.push(char::from(ALPHABET[(word >> (18 - 6 * index)) as usize & 63]));
            } else {
                text.push('=');
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use std::io::BufRead;
    use std::net::TcpListener;
    use std::net::TcpStream;

    use super::*;

    /// The length of a Block Manager attribution token.
    const BM_AUTH_TOKEN_LEN: usize = 124;

    /// Decodes canonical padded base64: `None` for any other text.
    fn unbase64(text: &str) -> Option<Vec<u8>> {
        let bytes = text.as_bytes();
        if !bytes.len().is_multiple_of(4) {
            return None;
        }
        let padding = bytes.iter().rev().take_while(|&&byte| byte == b'=').count();
        if padding > 2 {
            return None;
        }
        let mut decoded = Vec::with_capacity(bytes.len() / 4 * 3);
        let (mut word, mut bits) = (0_u32, 0_u32);
        for &byte in &bytes[..bytes.len() - padding] {
            let value = match byte {
                b'A'..=b'Z' => byte - b'A',
                b'a'..=b'z' => byte - b'a' + 26,
                b'0'..=b'9' => byte - b'0' + 52,
                b'+' => 62,
                b'/' => 63,
                _ => return None,
            };
            word = (word << 6) | u32::from(value);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                decoded.push(u8::try_from((word >> bits) & 0xff).ok()?);
            }
        }
        // The bits that pad the last byte are zero.
        (word & ((1 << bits) - 1) == 0).then_some(decoded)
    }

    #[test]
    fn base64_and_http_framing() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(&[0xfb, 0xff]), "+/8=");
        let plain = b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        assert_eq!(parse_response(plain).unwrap(), (200, b"{}".to_vec()));
        let chunked = b"HTTP/1.1 400 Bad Request\r\nTransfer-Encoding: chunked\r\n\r\n3\r\nabc\r\n2;x\r\nde\r\n0\r\n\r\n";
        assert_eq!(parse_response(chunked).unwrap(), (400, b"abcde".to_vec()));
        assert!(parse_response(b"HTTP/1.1 200 OK\r\n").is_err());
    }

    #[test]
    fn errors_and_redirects_follow_the_http_api() {
        let ok =
            json!({"http_status": 200, "body": {"result": {"status": "queued"}, "error": null}});
        assert_eq!(response_error(&ok), None);
        let rejected = json!({"http_status": 200, "body": {"result": null,
            "error": {"code": "MESSAGE_REJECTED", "message": "NonceReplay"}}});
        assert_eq!(response_error(&rejected).unwrap()["message"], "NonceReplay");
        let missing = json!({"http_status": 404, "body": "unknown"});
        assert_eq!(response_error(&missing).unwrap()["code"], "HTTP 404");
        for code in REDIRECTS {
            let error = json!({"code": code, "data": {"producers": ["10.0.0.3:8600"]}});
            assert_eq!(redirect(&error, "http").unwrap(), "http://10.0.0.3:8600/v2/avm/messages");
            assert_eq!(redirect(&error, "https").unwrap(), "https://10.0.0.3:8600/v2/avm/messages");
        }
        let error = json!({"code": "QUEUE_OVERFLOW", "data": {"producers": ["10.0.0.3:8600"]}});
        assert_eq!(redirect(&error, "http"), None);
        assert_eq!(
            redirect(&json!({"code": "WRONG_PRODUCER", "data": {"producers": []}}), "http"),
            None
        );
    }

    /// Serves one scripted response per connection and records the request
    /// lines and bodies it received.
    fn scripted_node(
        responses: Vec<(u16, Value)>,
    ) -> (String, std::thread::JoinHandle<Vec<(String, String)>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let handle = std::thread::Builder::new()
            .name("scripted-node".into())
            .spawn(move || {
                let mut requests = Vec::new();
                for (status, body) in responses {
                    let (stream, _) = listener.accept().unwrap();
                    let mut reader = std::io::BufReader::new(stream);
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let mut length = 0;
                    loop {
                        let mut header = String::new();
                        reader.read_line(&mut header).unwrap();
                        if header == "\r\n" {
                            break;
                        }
                        if let Some(value) =
                            header.to_ascii_lowercase().strip_prefix("content-length:")
                        {
                            length = value.trim().parse().unwrap();
                        }
                    }
                    let mut request = vec![0; length];
                    reader.read_exact(&mut request).unwrap();
                    requests.push((line.trim().to_owned(), String::from_utf8(request).unwrap()));
                    let body = body.to_string();
                    let mut stream = reader.into_inner();
                    write!(
                        stream,
                        "HTTP/1.1 {status} X\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    )
                    .unwrap();
                }
                requests
            })
            .unwrap();
        (address, handle)
    }

    #[test]
    fn submit_follows_the_redirect_and_polls_until_consumed() {
        let hash = [0xab; 32];
        let hash_hex = hex(&hash);
        let (producer, producer_node) = scripted_node(vec![
            (200, json!({"result": {"message_hash": hash_hex, "status": "queued"}, "error": null})),
            (200, json!({"result": {"message_hash": hash_hex, "status": "queued"}, "error": null})),
            (
                200,
                json!({"result": {"message_hash": hash_hex, "status": "consumed"}, "error": null}),
            ),
        ]);
        let (entry, entry_node) = scripted_node(vec![(
            400,
            json!({"result": null, "error": {"code": "WRONG_PRODUCER",
                "message": "Resend message to the active Block Producer",
                "data": {"producers": [producer]}}}),
        )]);
        let outcome = submit_external(
            &format!("http://{entry}"),
            Some("t0ken"),
            None,
            b"msg",
            hash,
            now() + 60,
        )
        .unwrap();
        assert_eq!(outcome["status"], "consumed");
        assert_eq!(outcome["posts"], 2);
        assert_eq!(outcome["polls"], 2);
        assert_eq!(outcome["error"], Value::Null);
        assert_eq!(outcome["url"], format!("http://{producer}/v2/avm/messages"));
        let entry_requests = entry_node.join().unwrap();
        assert_eq!(entry_requests[0].0, "POST /v2/avm/messages HTTP/1.1");
        let posted: Value = serde_json::from_str(&entry_requests[0].1).unwrap();
        assert_eq!(posted, json!([{"id": "avm-local-stand", "body": "bXNn"}]));
        let requests = producer_node.join().unwrap();
        assert_eq!(requests[0].1, entry_requests[0].1, "the same bytes are resent");
        assert_eq!(requests[1].0, format!("GET /v2/avm/messages/{hash_hex} HTTP/1.1"));
    }

    #[test]
    fn submit_through_caller_connections_follows_the_redirect_on_each_origin() {
        // The client sends the caller's bytes and hash as they are.
        let message = b"signed external message".to_vec();
        let hash = [0x5c; 32];
        let expire_at = now() + 60;
        let bm_auth_token = base64(&[0x5a; BM_AUTH_TOKEN_LEN]);
        let hash_hex = hex(&hash);
        let queued =
            json!({"result": {"message_hash": hash_hex, "status": "queued"}, "error": null});
        let consumed =
            json!({"result": {"message_hash": hash_hex, "status": "consumed"}, "error": null});
        for (code, redirect_during_poll) in
            [("WRONG_PRODUCER", false), ("NOT_BLOCK_PRODUCER", true), ("THREAD_MISMATCH", true)]
        {
            let (producer, producer_node) = scripted_node(vec![
                (200, queued.clone()),
                (200, consumed.clone()),
                (200, consumed.clone()),
            ]);
            let redirect = (
                400,
                json!({"result": null, "error": {"code": code, "message": "Resend",
                    "data": {"producers": [producer]}}}),
            );
            let (entry, entry_node) = if redirect_during_poll {
                scripted_node(vec![(200, queued.clone()), redirect])
            } else {
                scripted_node(vec![redirect])
            };
            // Record the origins independently of the test nodes' TCP sockets.
            let entry_origin = "https://entry.test:443";
            let producer_origin = format!("https://{producer}");
            let mut origins = Vec::new();
            let mut connect =
                |origin: &str, deadline: Instant| -> std::io::Result<Box<dyn Connection>> {
                    origins.push(origin.to_owned());
                    let target = if origin == entry_origin {
                        &entry
                    } else {
                        assert_eq!(origin, producer_origin);
                        &producer
                    };
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    Ok(Box::new(TcpStream::connect_timeout(&target.parse().unwrap(), remaining)?))
                };
            let outcome = submit_external_through(
                &mut connect,
                entry_origin,
                None,
                Some(&bm_auth_token),
                &message,
                hash,
                expire_at,
            )
            .unwrap();
            assert_eq!(outcome["status"], "consumed");
            assert_eq!(outcome["url"], format!("{producer_origin}/v2/avm/messages"));
            let status =
                message_status_through(&mut connect, &producer_origin, None, hash).unwrap();
            assert_eq!(status["status"], "consumed");
            let expected_entry_opens = if redirect_during_poll { 2 } else { 1 };
            let mut expected = vec![entry_origin; expected_entry_opens];
            expected.extend([producer_origin.as_str(); 3]);
            assert_eq!(origins, expected);

            let entry_requests = entry_node.join().unwrap();
            let producer_requests = producer_node.join().unwrap();
            let payload: Value = serde_json::from_str(&entry_requests[0].1).unwrap();
            assert_eq!(payload[0]["bm_auth_token"], bm_auth_token);
            let submitted = unbase64(payload[0]["body"].as_str().unwrap()).unwrap();
            assert_eq!(submitted, message);
            assert_eq!(producer_requests[0].1, entry_requests[0].1);
            let get = format!("GET /v2/avm/messages/{hash_hex} HTTP/1.1");
            for (method, body) in &producer_requests[1..] {
                assert_eq!(method, &get);
                assert!(body.is_empty());
            }
            if redirect_during_poll {
                assert_eq!(entry_requests[1].0, get);
            }
        }
    }

    #[test]
    fn https_submission_rejects_an_explicit_plain_http_producer() {
        let endpoint = "https://entry.test:443";
        let (entry, node) = scripted_node(vec![(
            400,
            json!({"error": {"code": "WRONG_PRODUCER", "data": {
                "producers": ["http://producer.test:80"]
            }}}),
        )]);
        let mut origins = Vec::new();
        let mut connect = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
            origins.push(origin.to_owned());
            if origin != endpoint {
                return Err(std::io::Error::other("unexpected origin"));
            }
            Ok(Box::new(TcpStream::connect(&entry)?))
        };
        let error = submit_external_through(
            &mut connect,
            endpoint,
            None,
            None,
            b"msg",
            [0x5a; 32],
            now() + 60,
        )
        .unwrap_err();
        let requests = node.join().unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(origins, [endpoint]);
        assert!(error.contains("producer redirect requires HTTPS"), "{error}");
    }

    #[test]
    fn submit_through_stalled_caller_connection_times_out_without_resubmitting() {
        let endpoint = "https://entry.test:443";
        let timeout = Duration::from_secs(15);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        // Keep the peer open without a reply, and bound a regression in the test itself.
        stream.set_read_timeout(Some(timeout + Duration::from_secs(2))).unwrap();
        let socket = stream.try_clone().unwrap();
        let mut stream = Some(stream);
        let mut connect = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
            assert_eq!(origin, endpoint);
            Ok(Box::new(stream.take().expect("only the original POST may open a connection")))
        };

        let started = Instant::now();
        let error = submit_external_through(
            &mut connect,
            endpoint,
            None,
            None,
            b"msg",
            [0x5a; 32],
            now() + 60,
        )
        .unwrap_err();
        assert!(socket.read_timeout().unwrap().unwrap() <= timeout);
        assert!(socket.write_timeout().unwrap().unwrap() <= timeout);
        assert!(started.elapsed() >= timeout - Duration::from_millis(100), "{error}");
        assert!(error.starts_with(&format!("POST {endpoint}/v2/avm/messages: ")), "{error}");
        drop(socket);

        peer.set_read_timeout(Some(timeout)).unwrap();
        let mut request = String::new();
        peer.read_to_string(&mut request).unwrap();
        let (headers, body) = request.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("POST /v2/avm/messages HTTP/1.1\r\n"));
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body, json!([{"id": "avm-local-stand", "body": "bXNn"}]));
    }

    #[test]
    fn the_cli_connection_keeps_plain_http_only() {
        let error =
            submit_external("https://entry.test:443", None, None, b"m", [0; 32], now() + 60)
                .unwrap_err();
        assert_eq!(error, "https://entry.test:443/v2/avm/messages: only http:// is supported");
    }

    #[test]
    fn submit_reports_a_rejection_and_a_refusal() {
        let hash = [0xcd; 32];
        let hash_hex = hex(&hash);
        let (node, handle) = scripted_node(vec![
            (200, json!({"result": {"message_hash": hash_hex, "status": "queued"}, "error": null})),
            (
                200,
                json!({"result": null, "error": {"code": "MESSAGE_REJECTED",
                "message": "AccountKeyNotAllowed", "data": {"producers": []}}}),
            ),
            (
                200,
                json!({"result": null, "error": {"code": "INVALID_MESSAGE",
                "message": "message m: invalid AVM external message: ExternalValueNotAllowed"}}),
            ),
        ]);
        let endpoint = format!("http://{node}");
        let rejected = submit_external(&endpoint, None, None, b"m", hash, now() + 60).unwrap();
        assert_eq!(rejected["status"], "failed");
        assert_eq!(rejected["error"]["code"], "MESSAGE_REJECTED");
        assert_eq!(rejected["error"]["message"], "AccountKeyNotAllowed");
        let refused = submit_external(&endpoint, None, None, b"m", hash, now() + 60).unwrap();
        assert_eq!(refused["status"], "refused");
        assert_eq!(refused["error"]["code"], "INVALID_MESSAGE");
        handle.join().unwrap();
    }

    #[test]
    fn submit_reports_a_message_still_queued_after_its_expiry_as_not_final() {
        let hash = [0xef; 32];
        let hash_hex = hex(&hash);
        let queued =
            json!({"result": {"message_hash": hash_hex, "status": "queued"}, "error": null});
        let (node, handle) = scripted_node(vec![(200, queued.clone()), (200, queued)]);
        let expired = now() - EXPIRY_MARGIN_SECONDS - 1;
        let outcome =
            submit_external(&format!("http://{node}"), None, None, b"m", hash, expired).unwrap();
        assert_eq!(outcome["status"], "not_final");
        assert_eq!((outcome["posts"].clone(), outcome["polls"].clone()), (json!(1), json!(1)));
        handle.join().unwrap();
    }

    #[test]
    fn submit_carries_the_token_of_the_block_manager() {
        // The response of `GET /v2/avm/bm_token` (block-manager http_server.rs).
        let token = base64(&[0x5a; BM_AUTH_TOKEN_LEN]);
        let (bm, bm_node) = scripted_node(vec![
            (
                200,
                json!({"bm_auth_token": token, "bm_id": hex(&[0x5a; 32]),
                "valid_from": 1, "valid_until": 2}),
            ),
            (503, json!("BM signing keys are not configured")),
        ]);
        let issued = bm_token(&format!("http://{bm}/")).unwrap();
        assert_eq!(issued, token);
        let error = bm_token(&format!("http://{bm}")).unwrap_err();
        assert!(error.contains("no BM token"), "{error}");
        let requests = bm_node.join().unwrap();
        assert_eq!(requests[0].0, "GET /v2/avm/bm_token HTTP/1.1");

        let hash = [0x12; 32];
        let consumed =
            json!({"result": {"message_hash": hex(&hash), "status": "consumed"}, "error": null});
        let (node, handle) = scripted_node(vec![(200, consumed.clone()), (200, consumed)]);
        let outcome =
            submit_external(&format!("http://{node}"), None, Some(&issued), b"m", hash, now() + 60)
                .unwrap();
        assert_eq!(outcome["status"], "consumed");
        let posted: Value = serde_json::from_str(&handle.join().unwrap()[0].1).unwrap();
        assert_eq!(
            posted,
            json!([{"id": "avm-local-stand", "body": "bQ==", "bm_auth_token": token}])
        );
    }
}
