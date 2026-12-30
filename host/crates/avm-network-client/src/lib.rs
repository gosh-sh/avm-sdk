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
use std::net::SocketAddr;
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
/// The status of a message whose outcome no node named: the answer to the POST
/// is neither a receipt nor a refusal of a node ([`post_status`]), or the node that accepted it
/// forgot it (after a time, or at a restart) or gave no answer. A block can
/// have executed the message.
const UNKNOWN: &str = "unknown";
const UNKNOWN_ADVICE: &str = "The outcome of the message is not known: a block can have executed it. Compare the state of the destination account with the one before the message. Before expire_at the same bytes can be sent again, they execute at most once; NonceReplay then means that the nonce is already used. Build a new message only after the account shows that this one did not execute.";
const IO_TIMEOUT: Duration = Duration::from_secs(15);
/// The name of the SDK in a request, as its scripts give it; a front of a
/// network can answer a request without a known name with `403`.
const USER_AGENT: &str = "avm-sdk/0.8.0";
/// Errors whose `error.data.producers` name the node to resend to.
const REDIRECTS: [&str; 3] = ["WRONG_PRODUCER", "NOT_BLOCK_PRODUCER", "THREAD_MISMATCH"];
/// Refusals before queueing. Retry the same bytes after the delay the node
/// gives or, without one, with exponential backoff.
const BODY_REFUSALS: [&str; 4] =
    ["TOO_MANY_LARGE_REQUESTS", "REQUEST_BODY_TIMEOUT", "SESSION_UNKNOWN", "RATE_EXCEEDED"];
/// Refusals of a node that does not take the message now ([`post_status`]);
/// another node can take it.
const NOT_ACCEPTING: [&str; 4] = [
    "503 Service Unavailable",
    "500 Internal Server Error",
    "RATE_EXCEEDED",
    "TOO_MANY_LARGE_REQUESTS",
];
const MAX_RESEND_PAUSE: Duration = Duration::from_secs(8);
/// The longest answer to a status read.
const MAX_RESPONSE_BYTES: usize = 16 << 20;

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

/// The networks that `--network` names, each with its nodes for sends
/// ([`submit_external`]) and its Block Managers for reads ([`bm_request`]).
const NETWORKS: [(&str, &str, &str); 2] = [
    (
        "shellnet",
        "https://shellnet-0.testbk.ackinacki.org,https://shellnet-1.testbk.ackinacki.org,https://shellnet-2.testbk.ackinacki.org,https://shellnet-3.testbk.ackinacki.org,https://shellnet-4.testbk.ackinacki.org",
        "https://shellnet.ackinacki.org,https://shellnet1.ackinacki.org",
    ),
    ("mainnet", "", "https://mainnet.ackinacki.org"),
];

/// The nodes and the Block Managers of a network, each separated by commas.
/// The list of nodes is empty while the network has no published one.
pub fn network_endpoints(network: &str) -> Result<(&'static str, &'static str), String> {
    let network = if network == "main" { "mainnet" } else { network };
    let known = NETWORKS.iter().find(|(name, ..)| *name == network);
    known.map(|(_, nodes, managers)| (*nodes, *managers)).ok_or_else(|| {
        let names = NETWORKS.map(|(name, ..)| name).join(", ");
        format!("unknown network {network}: the known ones are {names}")
    })
}

/// The Block Managers of the network whose whole node list in [`NETWORKS`] is
/// `nodes`: a node there that requires a token gets one of theirs.
fn managers_of(nodes: &str) -> Option<&'static str> {
    NETWORKS.iter().find(|network| network.1 == nodes).map(|network| network.2)
}

/// The addresses of `list` in the order in which a message asks them: a list
/// of [`NETWORKS`] begins at a place that the message hash chooses, so that not
/// every program asks the first one.
fn addresses<'a>(list: &'a str, message_hash: &[u8; 32]) -> Result<Vec<&'a str>, String> {
    if list.is_empty() {
        return Err(
            "this network has no published node address yet: name a node with --endpoint <url>"
                .into(),
        );
    }
    let mut addresses: Vec<_> = list.split(',').collect();
    if NETWORKS.iter().any(|(_, nodes, managers)| [*nodes, *managers].contains(&list)) {
        let first = usize::from(message_hash[0]) % addresses.len();
        addresses.rotate_left(first);
    }
    Ok(addresses)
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
/// `not_final`. An answer that names no outcome (`404`: the node does not know
/// the message) and an exchange without an answer do not end the wait; without
/// an outcome at its end the status is `unknown`, with an `advice`. So it is at
/// once when the answer to the POST names neither ([`post_status`]).
///
/// `endpoint` is one node or several, separated by commas. Of several the next
/// one gets the same bytes when one cannot be reached, gives no answer, answers
/// `403`, `404`, `429` or `5xx` without a known error, does not take the message
/// now ([`NOT_ACCEPTING`]), names no producer in a redirect, or is silent three
/// times in a row about a message it queued; each round of the list ends with a
/// pause. The network runs one nonce once, so the message cannot run twice.
/// Once a node can have taken the message and named no outcome, a refusal or a
/// failure of any node is reported as `unknown`.
///
/// A `bm_auth_token` (base64, from [`bm_token`]) travels with the message for
/// BM attribution.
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
/// With one node a timed-out POST returns a transport error with the native
/// outcome unknown; a status read without an answer is repeated until the wait
/// ends. The original message is resent only as [`submit_external`] says.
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

/// [`submit_external`]; with `until_queued` it reads no status and returns
/// `not_final` as soon as a node accepted the POST and named the hash.
#[allow(clippy::too_many_arguments)]
fn submit(
    mut connect: Option<&mut Connect>,
    endpoint: &str,
    token: Option<&str>,
    bm_auth_token: Option<&str>,
    message: &[u8],
    message_hash: [u8; 32],
    expire_at: u32,
) -> Result<Value, String> {
    let nodes = addresses(endpoint, &message_hash)?;
    let several = nodes.len() > 1;
    let remaining = expire_at.saturating_add(EXPIRY_MARGIN_SECONDS).saturating_sub(now());
    let deadline = Instant::now() + Duration::from_secs(remaining.into());
    let managers = managers_of(endpoint).map(|managers| addresses(managers, &message_hash));
    let mut managers = managers.transpose()?.map(Vec::into_iter);
    // Why no Block Manager of the network gave a token.
    let mut no_token = String::new();
    let message_hash = hex(&message_hash);
    let mut item = json!({ "id": "avm-local-stand", "body": base64(message) });
    if let Some(bm_auth_token) = bm_auth_token {
        item["bm_auth_token"] = json!(bm_auth_token);
    }
    let post_url = |node: &str| format!("{}/v2/avm/messages", node.trim_end_matches('/'));
    if connect.is_none() {
        if let Some(node) = nodes.iter().find(|node| !node.starts_with("http://")) {
            return Err(format!("{}: only http:// is supported", post_url(node)));
        }
    }
    let mut url = post_url(nodes[0]);
    // How many addresses of the list failed.
    let mut failed = 0;
    // Whether a node can have taken the message without naming its outcome.
    let mut reached = false;
    let (mut posts, mut polls) = (0_u32, 0_u32);
    // Whether a redirect was followed since the message last waited in a queue.
    let mut redirected = false;
    let mut resend_pause = POLL_INTERVAL;
    loop {
        let request = json!([item]).to_string();
        let posted = exchange_until(
            connect.as_deref_mut(),
            "POST",
            &url,
            token,
            Some(request.as_bytes()),
            None,
        );
        posts += 1;
        // An error without the advice came before any byte was sent.
        let sent = posted.as_ref().map_or_else(|error| error.contains(UNKNOWN_ADVICE), |_| true);
        let mut outcome = match posted {
            Err(error) if !several || !(reached || sent || now() < expire_at) => return Err(error),
            posted => posted.unwrap_or_else(no_answer),
        };
        let mut status = post_status(&outcome, &message_hash);
        let code = outcome["body"]["error"]["code"].as_str().unwrap_or_default();
        let mut go_on = match status {
            UNKNOWN => {
                matches!(outcome["http_status"].as_u64(), None | Some(403 | 404 | 429 | 500..))
            }
            _ => NOT_ACCEPTING.contains(&code),
        };
        reached |= status == UNKNOWN && sent;
        // The node still has the message of an earlier POST without an answer.
        if several && code == "DUPLICATE_MESSAGE" {
            status = "queued";
        }
        if status == "queued" {
            let mut silent = 0;
            let status_url = format!("{url}/{message_hash}");
            // An expired submission still gets one bounded status read.
            let end = if remaining == 0 { Instant::now() + POLL_INTERVAL } else { deadline };
            while Instant::now() < end {
                outcome = exchange_until(
                    connect.as_deref_mut(),
                    "GET",
                    &status_url,
                    token,
                    None,
                    Some(end),
                )
                .unwrap_or_else(no_answer);
                polls += 1;
                status = read_status(&outcome, &message_hash);
                if !matches!(status, "queued" | UNKNOWN) {
                    break;
                }
                let failure = matches!(outcome["http_status"].as_u64(), None | Some(500..));
                silent = if failure { silent + 1 } else { 0 };
                if several && silent == 3 && now() < expire_at {
                    (go_on, reached) = (true, true);
                    break;
                }
                let left = end.saturating_duration_since(Instant::now());
                std::thread::sleep(POLL_INTERVAL.min(left));
                redirected = false;
            }
        }
        let error = response_error(&outcome);
        let answered = error.as_ref().filter(|_| status != UNKNOWN);
        let refused = answered.and_then(|error| error["code"].as_str());
        let told = answered.and_then(|error| told_pause(error["message"].as_str()?));
        let pause = told.unwrap_or(resend_pause);
        if refused.is_some_and(|code| BODY_REFUSALS.contains(&code))
            && !(several && go_on && !redirected)
            && Duration::from_secs(expire_at.saturating_sub(now()).into()) > pause
        {
            std::thread::sleep(pause);
            if told.is_none() {
                resend_pause = (resend_pause * 2).min(MAX_RESEND_PAUSE);
            }
            continue;
        }
        // The refused message was not queued: the same bytes go again with a token.
        let supplied = match (refused, &mut managers) {
            (Some("BM_TOKEN_REQUIRED" | "INVALID_BM_TOKEN"), Some(managers))
                if bm_auth_token.is_none() && now() < expire_at =>
            {
                let token = first_answer(managers, |bm| {
                    let (path, deadline) = ("/v2/avm/bm_token", Instant::now() + IO_TIMEOUT);
                    let connect = connect.as_deref_mut();
                    let answer = ask_bm(connect, bm, true, "GET", path, None, deadline)?;
                    let token = answer["body"]["bm_auth_token"].as_str().map(str::to_owned);
                    token.ok_or_else(|| format!("{bm}: no BM token"))
                });
                token
                    .map(|token| item["bm_auth_token"] = json!(token))
                    .map_err(|failures| no_token = failures)
                    .is_ok()
            }
            _ => false,
        };
        if supplied {
            continue;
        }
        let target = answered.and_then(|error| redirect(error, scheme(&url)));
        let plain = scheme(&url) == "https"
            && target.as_ref().is_some_and(|target| !target.starts_with("https://"));
        // The node knows no producer to resend to.
        go_on |= target.is_none() && refused.is_some_and(|code| REDIRECTS.contains(&code));
        let left = Duration::from_secs(expire_at.saturating_sub(now()).into());
        if several && (go_on || plain) && !left.is_zero() {
            failed += 1;
            if failed % nodes.len() == 0 {
                std::thread::sleep(pause.min(left));
                resend_pause = (resend_pause * 2).min(MAX_RESEND_PAUSE);
            }
            url = post_url(nodes[failed % nodes.len()]);
            redirected = false;
            continue;
        }
        match target {
            Some(target) if now() < expire_at => {
                if plain {
                    return Err(format!("{url}: producer redirect requires HTTPS"));
                }
                url = target;
                if redirected {
                    std::thread::sleep(POLL_INTERVAL);
                }
                redirected = true;
            }
            _ => {
                let status = match status {
                    "queued" => "not_final",
                    "refused" | "failed" if reached => UNKNOWN,
                    status => status,
                };
                let mut report = json!({
                    "message_hash": message_hash,
                    "status": status,
                    "error": error,
                    "http_status": outcome["http_status"],
                    "url": url,
                    "posts": posts,
                    "polls": polls,
                });
                if status == UNKNOWN {
                    report["advice"] = json!(UNKNOWN_ADVICE);
                } else if !no_token.is_empty() {
                    report["advice"] =
                        json!(format!("No Block Manager of the network gave a token: {no_token}"));
                }
                return Ok(report);
            }
        }
    }
}

/// The record of an exchange that got no answer.
fn no_answer(error: String) -> Value {
    json!({ "body": { "error": { "code": "TRANSPORT_ERROR", "message": error } } })
}

/// One status read of a message this node queued. Of several nodes, separated
/// by commas, each one is asked until one says `consumed`; then `queued`
/// counts; a `failed` is `unknown`, as another node may have run the message.
/// The status is `unknown`,
/// with an `advice`, when the answer names no outcome, as `404` when the node
/// does not know the message.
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
    mut connect: Option<&mut Connect>,
    endpoint: &str,
    token: Option<&str>,
    message_hash: [u8; 32],
) -> Result<Value, String> {
    let nodes = addresses(endpoint, &message_hash)?;
    let message_hash = hex(&message_hash);
    let rank = |read: &Result<(&str, Value, String), String>| {
        let status = read.as_ref().map_or("", |(status, ..)| *status);
        [UNKNOWN, "failed", "queued", "consumed"].iter().position(|known| *known == status)
    };
    let mut best = Err(String::new());
    for node in &nodes {
        let url = format!("{}/v2/avm/messages/{message_hash}", node.trim_end_matches('/'));
        let read = exchange_until(connect.as_deref_mut(), "GET", &url, token, None, None)
            .map(|response| (read_status(&response, &message_hash), response, url));
        if best.is_err() || rank(&read) > rank(&best) {
            best = read;
        }
        if matches!(best, Ok(("consumed", ..))) {
            break;
        }
    }
    let (mut status, response, url) = best?;
    if status == "failed" && nodes.len() > 1 {
        status = UNKNOWN;
    }
    let mut report = json!({
        "message_hash": message_hash,
        "status": status,
        "error": response_error(&response),
        "http_status": response["http_status"],
        "url": url,
    });
    if status == UNKNOWN {
        report["advice"] = json!(UNKNOWN_ADVICE);
    }
    Ok(report)
}

/// The current BM attribution token of the Block Manager at `bm_endpoint`
/// (`GET /v2/avm/bm_token`), as the base64 text that
/// `POST /v2/avm/messages` takes in `bm_auth_token`. The client sends it as
/// the Block Manager gave it; the node checks it. Of several Block Managers,
/// separated by commas, the next one is asked when one fails.
pub fn bm_token(bm_endpoint: &str) -> Result<String, String> {
    first_answer(bm_endpoint.split(','), |bm| {
        let url = format!("{}/v2/avm/bm_token", bm.trim_end_matches('/'));
        let response = exchange("GET", &url, None, None)?;
        match (response["http_status"].as_u64(), response["body"]["bm_auth_token"].as_str()) {
            (Some(200), Some(token)) => Ok(token.to_owned()),
            _ => Err(format!("GET {url}: no BM token: {response}")),
        }
    })
}

/// The time to wait that the `message` of a refusal at the door tells.
fn told_pause(message: &str) -> Option<Duration> {
    let millis = message.strip_prefix("retry after ")?.strip_suffix(" ms")?;
    millis.parse().ok().map(Duration::from_millis)
}

/// The answer of the first of `block_managers` that gives one, or the
/// failures of all.
fn first_answer<'a, T>(
    block_managers: impl Iterator<Item = &'a str>,
    mut ask: impl FnMut(&'a str) -> Result<T, String>,
) -> Result<T, String> {
    let mut failures = Vec::new();
    for bm in block_managers {
        match ask(bm) {
            Ok(answer) => return Ok(answer),
            Err(failure) => failures.push(failure),
        }
    }
    Err(failures.join("; "))
}

/// Sends one read, for example `POST /graphql`, to the first Block Manager
/// that answers it, and returns the answer (`http_status` and `body`) with the
/// address of that Block Manager. Of several in `bm_endpoints`, separated by
/// commas, each is asked at most once: it must first say that its blocks are
/// fresh (`GET /v2/readiness`), and the next one is asked when it does not or
/// when the read gets no answer, `429` or `5xx`. The only one of a network that
/// [`network_endpoints`] lists must say so too. Nothing is remembered: each
/// call begins at the first address again. `connect`, if given, opens the
/// connections, as in [`submit_external_through`].
pub fn bm_request(
    mut connect: Option<&mut Connect>,
    bm_endpoints: &str,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
) -> Result<(Value, String), String> {
    let fresh = must_be_fresh(bm_endpoints);
    first_answer(bm_endpoints.split(','), |bm| {
        let deadline = Instant::now() + IO_TIMEOUT;
        let answer = ask_bm(connect.as_deref_mut(), bm, fresh, method, path, body, deadline)?;
        Ok((answer, bm.to_owned()))
    })
}

/// Whether a Block Manager of this list must be ready: one of several or of a
/// network, not a single one named by hand.
fn must_be_fresh(bm_endpoints: &str) -> bool {
    bm_endpoints.contains(',') || NETWORKS.iter().any(|network| network.2 == bm_endpoints)
}

/// The answer of one Block Manager, which must be ready first when `fresh`.
fn ask_bm(
    mut connect: Option<&mut Connect>,
    bm: &str,
    fresh: bool,
    method: &str,
    path: &str,
    body: Option<&[u8]>,
    deadline: Instant,
) -> Result<Value, String> {
    let (bm, deadline) = (bm.trim_end_matches('/'), Some(deadline));
    if fresh {
        let url = format!("{bm}/v2/readiness");
        let ready = exchange_until(connect.as_deref_mut(), "GET", &url, None, None, deadline)?;
        if ready["http_status"] != 200 {
            return Err(format!("GET {url}: the Block Manager is not ready: {ready}"));
        }
    }
    let url = format!("{bm}{path}");
    let answer = exchange_until(connect, method, &url, None, body, deadline)?;
    match answer["http_status"].as_u64() {
        None | Some(429 | 500..) => Err(format!("{method} {url}: {answer}")),
        _ => Ok(answer),
    }
}

/// One HTTP/1.1 request; an HTTP error status is a response too. The record
/// has the shape of the stand checks: `http_status` and the JSON `body` (or
/// its text when it is not JSON).
fn exchange(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&[u8]>,
) -> Result<Value, String> {
    exchange_until(None, method, url, token, body, None)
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

/// An explicit deadline is capped by [`IO_TIMEOUT`]. A caller's
/// connection has a deadline of [`IO_TIMEOUT`] when no deadline is given.
/// The deadline bounds connection setup, writes, reads, and receipt of the
/// complete response. An explicit deadline also applies [`MAX_RESPONSE_BYTES`].
/// A node can answer before it has taken the whole request and then close the
/// connection, so a complete response counts although a write or read failed.
fn exchange_until(
    connect: Option<&mut Connect>,
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<&[u8]>,
    deadline: Option<Instant>,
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
    let cap_response = deadline.is_some();
    let deadline = deadline.map(|deadline| deadline.min(Instant::now() + IO_TIMEOUT));
    let (mut connection, deadline) = if let Some(connect) = connect {
        let deadline = deadline.unwrap_or_else(|| Instant::now() + IO_TIMEOUT);
        if Instant::now() >= deadline {
            return Err(failed(&"the read deadline passed"));
        }
        let stream = connect(&format!("{scheme}://{authority}"), deadline)
            .map_err(|error| failed(&error))?;
        (ExchangeStream::Supplied(stream), Some(deadline))
    } else {
        let limit = deadline.unwrap_or_else(|| Instant::now() + IO_TIMEOUT);
        let stream = resolve(authority, limit, lookup)
            .and_then(|addresses| connect_any(&addresses, limit))
            .map_err(|error| failed(&error))?;
        (ExchangeStream::Tcp(stream), deadline)
    };
    // From here on the node can have taken a message whose POST got no answer.
    let failed = |error: &dyn std::fmt::Display| match method {
        "POST" if path.ends_with("/v2/avm/messages") => {
            failed(&format!("{UNKNOWN_ADVICE} Transport error: {error}"))
        }
        _ => failed(error),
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
        "{method} {path} HTTP/1.1\r\nHost: {authority}\r\nAccept: application/json\r\nUser-Agent: {USER_AGENT}\r\nConnection: close\r\n"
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
    let mut send = || -> Result<(), String> {
        if deadline.is_none() {
            let stream = connection.stream();
            return stream
                .write_all(request.as_bytes())
                .and_then(|()| stream.write_all(body))
                .map_err(|error| failed(&error));
        }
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
        Ok(())
    };
    let sent = send();
    let mut response = Vec::new();
    let mut receive = || -> Result<(), String> {
        if deadline.is_none() {
            connection.stream().read_to_end(&mut response).map_err(|error| failed(&error))?;
            return Ok(());
        }
        let mut chunk = [0_u8; 8192];
        while !cap_response || response.len() <= MAX_RESPONSE_BYTES {
            connection
                .set_timeout(timeout()?, TcpStream::set_read_timeout)
                .map_err(|error| failed(&error))?;
            match connection.stream().read(&mut chunk).map_err(|error| failed(&error))? {
                0 => break,
                read => response.extend_from_slice(&chunk[..read]),
            }
        }
        Ok(())
    };
    let received = receive();
    if cap_response && response.len() > MAX_RESPONSE_BYTES {
        return Err(failed(&"the response is too large"));
    }
    let transfer = sent.and(received);
    if !is_complete(&response, transfer.is_ok()) {
        transfer?;
        if method == "POST" && !response.is_empty() {
            return Ok(json!({ "http_status": null, "body": null }));
        }
        return Err(failed(&"incomplete HTTP response"));
    }
    if deadline.is_some_and(|deadline| Instant::now() > deadline) {
        return Err(failed(&"the read deadline passed"));
    }
    let (status, body) = parse_response(&response).map_err(|error| failed(&error))?;
    let text = String::from_utf8_lossy(&body).into_owned();
    let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
    Ok(json!({ "http_status": status, "body": body }))
}

/// The addresses of `authority` that `lookup` gives by `deadline`. Name
/// resolution in std has no time limit, so the lookup runs on a thread of its
/// own; one that ends after the deadline is left to finish.
fn resolve(
    authority: &str,
    deadline: Instant,
    lookup: fn(&str) -> std::io::Result<Vec<SocketAddr>>,
) -> Result<Vec<SocketAddr>, String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let authority = authority.to_owned();
    std::thread::Builder::new()
        .name("avm-name-lookup".into())
        .spawn(move || {
            let _ = sender.send(lookup(&authority));
        })
        .map_err(|error| error.to_string())?;
    match receiver.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        Ok(addresses) => addresses.map_err(|error| error.to_string()),
        Err(_) => Err("the read deadline passed during name resolution".into()),
    }
}

fn lookup(authority: &str) -> std::io::Result<Vec<SocketAddr>> {
    Ok(std::net::ToSocketAddrs::to_socket_addrs(authority)?.collect())
}

/// Connects to the first of `addresses` that accepts by `deadline`.
fn connect_any(addresses: &[SocketAddr], deadline: Instant) -> Result<TcpStream, String> {
    let mut last_error = "no address".to_owned();
    for address in addresses {
        let rest = deadline.saturating_duration_since(Instant::now());
        if rest.is_zero() {
            return Err("the read deadline passed".into());
        }
        match TcpStream::connect_timeout(address, rest) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = format!("{address}: {error}"),
        }
    }
    Err(last_error)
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
            if body != b"\r\n" && !body.ends_with(b"\r\n\r\n") {
                return Err("truncated HTTP trailer".into());
            }
            return Ok((status, decoded));
        }
        decoded.extend_from_slice(body.get(..size).ok_or("truncated HTTP chunk")?);
        body = body.get(size + 2..).ok_or("truncated HTTP chunk")?;
    }
}

/// A clean EOF delimits only replies without an explicit length.
fn is_complete(response: &[u8], eof: bool) -> bool {
    let Some(end) = response.windows(4).position(|window| window == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&response[..end]);
    let header = |name: &str| {
        head.split("\r\n")
            .filter_map(|line| line.split_once(':'))
            .find(|(key, _)| key.trim().eq_ignore_ascii_case(name))
            .map(|(_, value)| value.trim())
    };
    match (header("transfer-encoding"), header("content-length")) {
        (Some(encoding), None) => {
            encoding.eq_ignore_ascii_case("chunked") && parse_response(response).is_ok()
        }
        (None, Some(length)) => length.parse::<usize>() == Ok(response.len() - (end + 4)),
        (None, None) => eof,
        (Some(_), Some(_)) => false,
    }
}

/// A staging receipt and an explicit ingress refusal are the two known POST outcomes.
fn post_status(post: &Value, hash: &str) -> &'static str {
    let body = &post["body"];
    if !body["result"].is_null() {
        return if read_status(post, hash) == "queued" { "queued" } else { UNKNOWN };
    }
    let error = &body["error"];
    let id = &error["data"]["message_hash"];
    // A node that refuses before it reads the message names it with an empty hash.
    let unnamed = id.is_null() || id == "";
    if !unnamed && id != hash {
        return UNKNOWN;
    }
    let code = error["code"].as_str().unwrap_or_default();
    if unnamed && matches!(post["http_status"].as_u64(), Some(502 | 504)) {
        return UNKNOWN;
    }
    if REDIRECTS.contains(&code)
        || BODY_REFUSALS.contains(&code)
        || matches!(
            code,
            "INVALID_MESSAGE"
                | "MESSAGE_EXPIRED"
                | "BM_TOKEN_REQUIRED"
                | "INVALID_BM_TOKEN"
                | "TICKET_REQUIRED"
                | "INVALID_TICKET"
                | "TICKET_REFUSED"
                | "TICKET_MISMATCH"
                | "TOO_MANY_REQUESTS_IN_QUEUE"
                | "DUPLICATE_MESSAGE"
                | "QUEUE_OVERFLOW"
                | "MESSAGE_REJECTED"
                | "400 Bad Request"
                | "503 Service Unavailable"
        )
        || post["http_status"] == 500
            && code == "500 Internal Server Error"
            && error["message"] == "Node does not accept messages"
    {
        "refused"
    } else {
        UNKNOWN
    }
}

/// GET reports only a known state or an identified node rejection.
fn read_status(exchange: &Value, hash: &str) -> &'static str {
    let body = &exchange["body"];
    let error = &body["error"];
    let result = &body["result"];
    if result.is_null() && error["data"]["message_hash"] == hash {
        let code = error["code"].as_str().unwrap_or_default();
        if REDIRECTS.contains(&code)
            || exchange["http_status"] == 200
                && matches!(code, "MESSAGE_REJECTED" | "MESSAGE_EXPIRED" | "QUEUE_OVERFLOW")
        {
            return "failed";
        }
    }
    if exchange["http_status"] != 200 || !error.is_null() || result["message_hash"] != hash {
        return UNKNOWN;
    }
    match result["status"].as_str() {
        Some("queued") => "queued",
        Some("consumed") => "consumed",
        _ => UNKNOWN,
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
#[path = "several_addresses_tests.rs"]
mod several_addresses;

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
                    "data": {"producers": [producer], "message_hash": hash_hex}}}),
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
        // A network of the SDK needs the caller's connections; a send says so at once.
        let (nodes, _) = network_endpoints("shellnet").unwrap();
        let error = submit_external(nodes, None, None, b"m", [0; 32], now() + 60).unwrap_err();
        assert!(error.ends_with("only http:// is supported"), "{error}");
    }

    #[test]
    fn the_token_comes_from_the_next_block_manager_when_one_fails() {
        let (without_key, _) = scripted_node(vec![(503, json!("no signing key"))]);
        let (bm, _) = scripted_node(vec![(200, json!({"bm_auth_token": "dG9rZW4="}))]);
        let list = format!("http://127.0.0.1:9,http://{without_key},http://{bm}/");
        assert_eq!(bm_token(&list).unwrap(), "dG9rZW4=");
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
                "message": "AccountKeyNotAllowed", "data": {"producers": [], "message_hash": hash_hex}}}),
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
        let (node, handle) = scripted_node(vec![status_of(hash, "queued"), (200, consumed)]);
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

    fn status_of(hash: [u8; 32], status: &str) -> (u16, Value) {
        (200, json!({"result": {"message_hash": hex(&hash), "status": status}, "error": null}))
    }

    /// Submits to a node with these answers and counts the exchanges.
    fn submit_scripted(
        responses: Vec<(u16, Value)>,
        hash: [u8; 32],
        expire_at: u32,
    ) -> (Value, usize) {
        let (node, _) = scripted_node(responses);
        let mut exchanges = 0;
        let mut connect = |_: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
            exchanges += 1;
            Ok(Box::new(TcpStream::connect(&node)?))
        };
        let outcome =
            submit_external_through(&mut connect, ENTRY, None, None, b"msg", hash, expire_at)
                .unwrap();
        (outcome, exchanges)
    }

    const ENTRY: &str = "http://entry.test:80";

    /// A node forgets the status of a message after a time and at a restart. It
    /// then answers 404, also for a message that a block executed.
    #[test]
    fn submit_reports_an_accepted_message_that_the_node_forgot_as_unknown() {
        let hash = [0xa1; 32];
        let expired = now() - EXPIRY_MARGIN_SECONDS - 1;
        let (outcome, exchanges) = submit_scripted(
            vec![status_of(hash, "queued"), (404, json!("the message is not known"))],
            hash,
            expired,
        );
        assert_eq!(outcome["status"], "unknown", "{outcome}");
        assert_eq!(outcome["http_status"], 404);
        let advice = outcome["advice"].as_str().unwrap();
        assert!(advice.contains("same bytes") && advice.contains("account"), "{advice}");
        assert_eq!(exchanges, 2);
    }

    /// Only an answer 200 or a redirect names an outcome. Another answer to a read,
    /// also one with an error object, says nothing about the message.
    #[test]
    fn submit_goes_on_asking_after_answers_without_an_outcome() {
        let hash = [0xa2; 32];
        let (outcome, exchanges) = submit_scripted(
            vec![
                status_of(hash, "queued"),
                (503, json!({"result": null, "error": {"code": "TOO_MANY_LARGE_REQUESTS"}})),
                (500, json!("Web Server state not found")),
                (404, json!("the message is not known")),
                status_of(hash, "consumed"),
            ],
            hash,
            now() + 60,
        );
        assert_eq!(outcome["status"], "consumed", "{outcome}");
        assert_eq!((outcome["posts"].clone(), outcome["polls"].clone()), (json!(1), json!(4)));
        assert!(outcome.get("advice").is_none());
        assert_eq!(exchanges, 5);
    }

    /// The node that took the message restarts: its connections fail for a while.
    #[test]
    fn submit_goes_on_asking_when_the_node_cannot_be_reached() {
        let hash = [0xa3; 32];
        for (expire_at, expected) in
            [(now() + 60, "consumed"), (now() - EXPIRY_MARGIN_SECONDS - 1, "unknown")]
        {
            let responses = match expected {
                "consumed" => vec![status_of(hash, "queued"), status_of(hash, "consumed")],
                _ => vec![status_of(hash, "queued")],
            };
            let (node, handle) = scripted_node(responses);
            let mut opened = 0;
            let mut connect = |_: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
                opened += 1;
                if opened == 2 {
                    return Err(std::io::ErrorKind::ConnectionRefused.into());
                }
                Ok(Box::new(TcpStream::connect(&node)?))
            };
            let outcome =
                submit_external_through(&mut connect, ENTRY, None, None, b"msg", hash, expire_at)
                    .expect("the message was accepted: its outcome is reported");
            assert_eq!(outcome["status"], expected, "{outcome}");
            handle.join().unwrap();
        }
    }

    /// A gateway in front of the node can have passed the message on before it
    /// answers `502` or `504`. An error that a node names stays a refusal, also
    /// under these statuses.
    #[test]
    fn submit_reports_a_gateway_answer_to_the_post_as_unknown() {
        for status in [502, 504] {
            for body in [json!("<html>Bad Gateway</html>"), json!({"error": "upstream"})] {
                let (outcome, exchanges) =
                    submit_scripted(vec![(status, body)], [0xa5; 32], now() + 60);
                assert_eq!(outcome["status"], "unknown", "{outcome}");
                assert_eq!(outcome["http_status"], status);
                assert_eq!(outcome["error"]["code"], format!("HTTP {status}"));
                let advice = outcome["advice"].as_str().unwrap();
                assert!(advice.contains("same bytes") && advice.contains("account"), "{advice}");
                assert_eq!(exchanges, 1, "the message is sent once");
            }
            let (ambiguous, _) =
                submit_scripted(vec![refusal(status, "NAMED")], [0xa6; 32], now() + 60);
            assert_eq!(ambiguous["status"], "unknown");
            let hash = [0xa6; 32];
            let mut queue_full = refusal(status, "QUEUE_OVERFLOW");
            queue_full.1["error"]["data"] = json!({"message_hash": hex(&hash)});
            let (outcome, _) = submit_scripted(vec![queue_full], hash, now() + 60);
            assert_eq!(outcome["status"], "refused", "{outcome}");
            assert!(outcome.get("advice").is_none());
        }
    }

    /// The node can have taken a message whose POST got no answer. A connection
    /// that was never opened carried nothing.
    #[test]
    fn submit_says_that_the_outcome_is_unknown_when_the_connection_of_the_post_is_lost() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let node = std::thread::Builder::new()
            .name("silent-node".into())
            .spawn(move || {
                for _ in 0..2 {
                    let (mut stream, _) = listener.accept().unwrap();
                    let mut request = Vec::new();
                    while !request.ends_with(br#""}]"#) {
                        let mut byte = [0];
                        stream.read_exact(&mut byte).unwrap();
                        request.push(byte[0]);
                    }
                }
            })
            .unwrap();
        let hash = [0xa4; 32];
        let direct = submit_external(&endpoint, None, None, b"msg", hash, now() + 60);
        let mut open = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
            Ok(Box::new(TcpStream::connect(origin.strip_prefix("http://").unwrap())?))
        };
        let through =
            submit_external_through(&mut open, &endpoint, None, None, b"msg", hash, now() + 60);
        node.join().unwrap();
        for error in [direct.unwrap_err(), through.unwrap_err()] {
            assert!(error.starts_with(&format!("POST {endpoint}/v2/avm/messages: ")), "{error}");
            assert!(error.contains("outcome of the message is not known"), "{error}");
            assert!(error.contains("same bytes") && error.contains("account"), "{error}");
        }

        let mut refuse = |_: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
            Err(std::io::ErrorKind::ConnectionRefused.into())
        };
        let error =
            submit_external_through(&mut refuse, ENTRY, None, None, b"msg", hash, now() + 60)
                .unwrap_err();
        assert!(!error.contains("not known"), "{error}");
    }

    /// `failed` is an outcome that the node named; one read asks once.
    #[test]
    fn message_status_reports_an_answer_without_an_outcome_as_unknown() {
        let hash = [0xa5; 32];
        let rejected = json!({"result": null,
            "error": {"code": "MESSAGE_REJECTED", "message": "NonceReplay",
                "data": {"message_hash": hex(&hash)}}});
        let busy = json!({"result": null, "error": {"code": "TOO_MANY_LARGE_REQUESTS"}});
        let (node, handle) = scripted_node(vec![
            (404, json!("the message is not known")),
            (503, busy),
            (200, rejected),
            status_of(hash, "consumed"),
        ]);
        for (expected, http_status) in
            [("unknown", 404), ("unknown", 503), ("failed", 200), ("consumed", 200)]
        {
            let read = message_status(&format!("http://{node}"), None, hash).unwrap();
            assert_eq!(read["status"], expected, "{read}");
            assert_eq!(read["http_status"], http_status);
            assert_eq!(read["advice"].is_string(), expected == "unknown", "{read}");
        }
        handle.join().unwrap();
    }

    /// Answers every request with `answer` on its own thread.
    fn custom_node(answer: fn(TcpStream)) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        std::thread::Builder::new()
            .name("test-node".into())
            .spawn(move || {
                for stream in listener.incoming() {
                    let mut stream = stream.unwrap();
                    let mut request = [0_u8; 4096];
                    let _ = stream.read(&mut request);
                    std::thread::Builder::new()
                        .name("custom-answer".into())
                        .spawn(move || answer(stream))
                        .unwrap();
                }
            })
            .unwrap();
        address
    }

    /// Takes `takes` bytes of the request and gives `answer`; then the
    /// connection ends or, with `resets`, fails.
    struct CutConnection {
        takes: usize,
        answer: &'static [u8],
        resets: bool,
    }

    impl Read for CutConnection {
        fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
            if self.answer.is_empty() && self.resets {
                return Err(std::io::ErrorKind::ConnectionReset.into());
            }
            self.answer.read(buffer)
        }
    }

    impl Write for CutConnection {
        fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
            if self.takes == 0 {
                return Err(std::io::ErrorKind::BrokenPipe.into());
            }
            let written = buffer.len().min(self.takes);
            self.takes -= written;
            Ok(written)
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Connection for CutConnection {
        fn set_io_timeout(&mut self, _: Duration) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A node that refuses a message from its headers does not have to take
    /// the body: its answer counts although the request was not sent in full.
    #[test]
    fn a_complete_answer_counts_when_the_node_closes_before_the_whole_request() {
        let node = custom_node(|mut stream| {
            let answer = r#"{"error":{"code":"WRONG_PRODUCER"}}"#;
            let answer =
                format!("HTTP/1.1 400 X\r\ncontent-length: {}\r\n\r\n{answer}", answer.len());
            // In one write: the close below can drop a part that is not sent yet.
            stream.write_all(answer.as_bytes()).unwrap();
            let _ = stream.read_exact(&mut [0; 64 << 10]);
        });
        let url = format!("http://{node}/v2/avm/messages");
        for length in [100_000, 1_000_000, 4_000_000] {
            let answer = exchange("POST", &url, None, Some(&vec![b' '; length]))
                .unwrap_or_else(|error| panic!("{length} bytes: {error}"));
            assert_eq!(answer["http_status"], 400);
            assert_eq!(response_error(&answer).unwrap()["code"], "WRONG_PRODUCER");
        }
    }

    #[test]
    fn only_a_complete_answer_counts_after_a_failed_write_or_read() {
        const PLAIN: &[u8] = b"HTTP/1.1 400 X\r\nContent-Length: 2\r\n\r\n{}";
        const CHUNKED: &[u8] =
            b"HTTP/1.1 400 X\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n";
        const WHOLE: usize = usize::MAX;
        let post = |takes: usize, answer: &'static [u8], resets: bool| {
            let mut connect = |_: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
                Ok(Box::new(CutConnection { takes, answer, resets }))
            };
            let url = "https://entry.test:443/v2/avm/messages";
            exchange_until(Some(&mut connect), "POST", url, None, Some(&[b' '; 1000]), None)
        };

        for answer in [PLAIN, CHUNKED] {
            for (takes, resets) in [(WHOLE, false), (WHOLE, true), (500, false), (500, true)] {
                let expected = json!({"http_status": 400, "body": {}});
                assert_eq!(post(takes, answer, resets).unwrap(), expected, "{takes} {resets}");
            }
        }
        let without_a_length = b"HTTP/1.1 400 X\r\n\r\n{}";
        for answer in [
            &PLAIN[..PLAIN.len() - 1],
            &CHUNKED[..CHUNKED.len() - 7],
            &PLAIN[..20],
            without_a_length,
            b"",
        ] {
            let error = post(500, answer, true).unwrap_err();
            assert!(error.ends_with(": broken pipe"), "{error}");
            let error = post(WHOLE, answer, true).unwrap_err();
            assert!(error.ends_with(": connection reset"), "{error}");
        }
    }

    fn refusal(status: u16, code: &str) -> (u16, Value) {
        (status, json!({"result": null, "error": {"code": code, "message": "retry later"}}))
    }

    #[test]
    fn submit_sends_a_refused_large_body_again() {
        let hash = [0x25; 32];
        let responses = vec![
            refusal(503, "TOO_MANY_LARGE_REQUESTS"),
            refusal(408, "REQUEST_BODY_TIMEOUT"),
            (429, json!({"error": {"code": "RATE_EXCEEDED", "message": "retry after 120 ms"}})),
            refusal(403, "SESSION_UNKNOWN"),
            status_of(hash, "queued"),
            status_of(hash, "consumed"),
        ];
        let (node, handle) = scripted_node(responses);
        let started = Instant::now();
        let outcome =
            submit_external(&format!("http://{node}"), None, None, b"msg", hash, now() + 60)
                .unwrap();
        assert_eq!(outcome["status"], "consumed");
        assert_eq!((&outcome["posts"], &outcome["polls"]), (&json!(5), &json!(1)));
        assert!(started.elapsed() >= 3 * POLL_INTERVAL, "the pause doubles");
        let requests = handle.join().unwrap();
        assert_eq!(requests[0], requests[1]);
        for request in &requests[2..5] {
            assert_eq!(requests[0], *request, "the same bytes are sent again");
        }
    }

    #[test]
    fn submit_reports_a_refused_large_body_at_the_expiry() {
        let expire_at = now() + 5;
        let (outcome, exchanges) = submit_scripted(
            vec![refusal(503, "TOO_MANY_LARGE_REQUESTS"); 12],
            [0x26; 32],
            expire_at,
        );
        assert_eq!(outcome["status"], "refused");
        assert_eq!(outcome["error"]["code"], "TOO_MANY_LARGE_REQUESTS");
        assert!(exchanges >= 2, "{exchanges:?}");
        assert_eq!(outcome["posts"], json!(exchanges));
    }

    #[test]
    fn submit_leaves_other_refusals_to_the_caller() {
        for (status, code) in [
            (503, "503 Service Unavailable"),
            (200, "QUEUE_OVERFLOW"),
            (403, "TICKET_REQUIRED"),
            (403, "INVALID_TICKET"),
            (403, "TICKET_REFUSED"),
            (403, "TICKET_MISMATCH"),
        ] {
            let (outcome, exchanges) =
                submit_scripted(vec![refusal(status, code)], [0x27; 32], now() + 60);
            assert_eq!(outcome["status"], "refused");
            assert_eq!(outcome["error"]["code"], code);
            assert_eq!(exchanges, 1);
        }
    }

    #[test]
    fn a_short_post_reply_is_unknown_even_on_clean_eof() {
        for answer in [
            &b"HTTP/1.1 200 OK\r\nContent-Length: 300\r\n\r\n{"[..],
            &b"HTTP/1.1 200 OK\r\nContent-Length: 300\r\n\r\n{\"error\":{\"code\":\"QUEUE_OVERFLOW\"}}"[..],
        ] {
            let mut open = |_: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
                Ok(Box::new(CutConnection { takes: usize::MAX, answer, resets: false }))
            };
            let lost = submit_external_through(&mut open, ENTRY,None,None,b"m",[3;32],now()+60).unwrap();
            assert_eq!(lost["status"],"unknown");
            assert_eq!(lost["advice"],UNKNOWN_ADVICE);
        }
    }

    #[test]
    fn ambiguous_receipts_are_unknown() {
        let hash = [3; 32];
        for reply in [
            (
                500,
                json!({"error":{"code":"500 Internal Server Error","message":"The status of message is unknown"}}),
            ),
            refusal(504, "UPSTREAM_TIMEOUT"),
            refusal(504, "QUEUE_OVERFLOW"),
            (200, json!("{")),
            status_of([4; 32], "queued"),
            status_of(hash, "unexpected"),
        ] {
            let (outcome, requests) = submit_scripted(vec![reply], hash, now() + 60);
            assert_eq!(outcome["status"], "unknown", "{outcome}");
            assert_eq!(requests, 1);
            assert_eq!(outcome["advice"], UNKNOWN_ADVICE);
        }
    }

    #[test]
    fn unrelated_statuses_are_unknown() {
        let hash = [3; 32];
        for reply in [
            status_of([4; 32], "consumed"),
            status_of(hash, "unexpected"),
            (200, json!({"result":{}})),
            (
                200,
                json!({"error":{"code":"MESSAGE_REJECTED","data":{"message_hash":hex(&[4;32])}}}),
            ),
        ] {
            let (node, handle) = scripted_node(vec![reply.clone()]);
            let outcome = message_status(&format!("http://{node}"), None, hash).unwrap();
            assert_eq!(outcome["status"], "unknown", "{outcome}");
            handle.join().unwrap();
            let (outcome, _) = submit_scripted(
                vec![status_of(hash, "queued"), reply, status_of(hash, "consumed")],
                hash,
                now() + 60,
            );
            assert_eq!(outcome["polls"], 2);
            assert_eq!(outcome["status"], "consumed");
        }
    }

    /// The requests of the SDK name it, as those of its scripts do.
    #[test]
    fn a_request_names_the_sdk() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let node = std::thread::Builder::new()
            .name("header-node".into())
            .spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    stream.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let _ = stream.write_all(b"HTTP/1.1 404 X\r\ncontent-length: 0\r\n\r\n");
                String::from_utf8(request).unwrap()
            })
            .unwrap();
        let _ = bm_token(&endpoint);
        let request = node.join().unwrap();
        assert!(request.contains("\r\nUser-Agent: avm-sdk/"), "{request}");
    }
}
