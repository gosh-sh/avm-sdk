//! A send and a read that have several addresses, against scripted servers.

use std::io::BufRead;
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::Mutex;

use super::*;

const HASH: [u8; 32] = [0x5c; 32];
/// Nothing listens there.
const GONE: &str = "http://127.0.0.1:9";

type Answer = Option<(u16, Value)>;
/// The request lines and bodies that a server got.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

/// A server that answers each request by its method and path; after `None` it
/// closes the connection without an answer.
fn server(mut answer: impl FnMut(&str) -> Answer + Send + 'static) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let requests = seen.clone();
    std::thread::Builder::new()
        .name("scripted-server".into())
        .spawn(move || {
            for stream in listener.incoming() {
                let mut reader = std::io::BufReader::new(stream.unwrap());
                let (mut line, mut length) = (String::new(), 0);
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header.trim().is_empty() {
                        break;
                    }
                    if let Some(value) = header.strip_prefix("Content-Length:") {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let line = line.trim_end().trim_end_matches(" HTTP/1.1").to_owned();
                requests.lock().unwrap().push((line.clone(), String::from_utf8(body).unwrap()));
                if let Some((status, body)) = answer(&line) {
                    let body = body.to_string();
                    let length = body.len();
                    let _ = write!(
                        reader.into_inner(),
                        "HTTP/1.1 {status} X\r\ncontent-length: {length}\r\n\r\n{body}"
                    );
                }
            }
        })
        .unwrap();
    (address, seen)
}

/// The requests of `seen` that begin with `method`.
fn count(seen: &Seen, method: &str) -> usize {
    seen.lock().unwrap().iter().filter(|(line, _)| line.starts_with(method)).count()
}

fn state(status: &str) -> Answer {
    Some((200, json!({"result": {"message_hash": hex(&HASH), "status": status}, "error": null})))
}

fn error(status: u16, code: &str, message: &str, producers: &[&str]) -> Answer {
    let data = json!({"message_hash": hex(&HASH), "producers": producers});
    Some((
        status,
        json!({"result": null, "error": {"code": code, "message": message, "data": data}}),
    ))
}

/// A node that queues the message and then gives `outcome` for it.
fn node(outcome: Answer) -> (String, Seen) {
    server(move |line| if line.starts_with("POST") { state("queued") } else { outcome.clone() })
}

fn replay() -> Answer {
    error(200, "MESSAGE_REJECTED", "NonceReplay", &[])
}

/// A send over the client's own connections or over those of the caller.
fn send(through: bool, list: &[&str]) -> Value {
    let list = list.join(",");
    if !through {
        return submit_external(&list, None, None, b"msg", HASH, now() + 60).unwrap();
    }
    let mut connect = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
        Ok(Box::new(TcpStream::connect(origin.strip_prefix("http://").unwrap())?))
    };
    submit_external_through(&mut connect, &list, None, None, b"msg", HASH, now() + 60).unwrap()
}

#[test]
fn a_network_name_gives_its_nodes_and_block_managers() {
    let (nodes, managers) = network_endpoints("shellnet").unwrap();
    assert_eq!((nodes.split(',').count(), managers.split(',').count()), (5, 2));
    let mainnet = network_endpoints("mainnet").unwrap();
    assert_eq!(mainnet, network_endpoints("main").unwrap());
    for entry in [nodes, managers, mainnet.1].join(",").split(',') {
        let domain = entry.strip_prefix("https://").unwrap();
        assert!(domain.ends_with(".ackinacki.org"), "{entry}");
    }
    let unknown = network_endpoints("othernet").unwrap_err();
    assert!(unknown.contains("shellnet, mainnet"), "{unknown}");

    // The message chooses the first entry of a network; a list by hand keeps its order.
    let mut hash = HASH;
    for (byte, first) in [(0, 0), (3, 3), (6, 1)] {
        hash[0] = byte;
        let order = addresses(nodes, &hash).unwrap();
        assert_eq!(order[0], nodes.split(',').nth(first).unwrap());
        assert_eq!(order.len(), 5);
        assert_eq!(addresses("http://a,http://b", &hash).unwrap(), ["http://a", "http://b"]);
    }
    // A network without a published node.
    let missing = submit_external(mainnet.0, None, None, b"msg", HASH, now() + 60).unwrap_err();
    assert!(missing.contains("no published node address"), "{missing}");
    assert_eq!(message_status(mainnet.0, None, HASH).unwrap_err(), missing);
}

#[test]
fn a_send_passes_over_each_node_that_refuses_the_connection() {
    for through in [false, true] {
        for gone in 0..3 {
            let nodes = [(); 3].map(|()| node(state("consumed")));
            let mut list = nodes.each_ref().map(|(address, _)| address.as_str());
            list[gone] = GONE;
            let outcome = send(through, &list);
            assert_eq!(outcome["status"], "consumed", "{outcome}");
            assert_eq!(nodes.iter().map(|(_, seen)| count(seen, "POST")).sum::<usize>(), 1);
        }
    }
}

#[test]
fn a_node_without_an_answer_is_followed_by_the_next_with_the_same_bytes() {
    let (cut, first) = server(|_| None);
    let (good, second) = node(state("consumed"));
    let outcome = send(false, &[&cut, &good]);
    assert_eq!((&outcome["status"], &outcome["posts"]), (&json!("consumed"), &json!(2)));
    assert_eq!(first.lock().unwrap()[0], second.lock().unwrap()[0]);
}

#[test]
fn a_refusal_after_a_lost_answer_leaves_the_outcome_unknown() {
    for through in [false, true] {
        for lost in [None, Some((502, json!("Bad Gateway")))] {
            let (first, _) = server(move |_| lost.clone());
            let expired = || error(200, "MESSAGE_EXPIRED", "expired", &[]);
            for ((second, _), code) in [
                (node(replay()), "MESSAGE_REJECTED"),
                (node(expired()), "MESSAGE_EXPIRED"),
                (server(move |_| expired()), "MESSAGE_EXPIRED"),
            ] {
                let outcome = send(through, &[&first, &second]);
                assert_eq!(outcome["status"], UNKNOWN, "{outcome}");
                assert_eq!(outcome["advice"], UNKNOWN_ADVICE);
                assert_eq!(outcome["error"]["code"], code);
            }
        }
    }
}

#[test]
fn a_refusal_stays_clear_when_no_other_node_got_the_message() {
    for not_accepting in [
        None,
        error(503, "503 Service Unavailable", "", &[]),
        error(500, "500 Internal Server Error", "Node does not accept messages", &[]),
    ] {
        let first = match not_accepting {
            None => GONE.to_owned(),
            answer => server(move |_| answer.clone()).0,
        };
        let (rejects, _) = node(replay());
        assert_eq!(send(false, &[&first, &rejects])["status"], "failed");
        let (refuses, seen) = server(|_| error(200, "QUEUE_OVERFLOW", "full", &[]));
        assert_eq!(send(false, &[&first, &refuses, GONE])["status"], "refused");
        assert_eq!(count(&seen, "POST"), 1);
    }
}

#[test]
fn an_answer_of_a_front_is_followed_by_the_next_node() {
    for status in [429, 500, 502, 503] {
        let (front, _) = server(move |_| Some((status, json!("busy"))));
        let outcome = send(false, &[&front, &node(state("consumed")).0]);
        assert_eq!((&outcome["status"], &outcome["posts"]), (&json!("consumed"), &json!(2)));
    }
}

#[test]
fn the_status_is_asked_where_the_message_is_queued() {
    let mut reads = 0;
    let (queued, seen) = server(move |line| {
        reads += usize::from(line.starts_with("GET"));
        state(if reads < 3 { "queued" } else { "consumed" })
    });
    let (other, unasked) = server(|_| Some((404, json!("not known"))));
    assert_eq!(send(false, &[&queued, &other])["status"], "consumed");
    assert_eq!((count(&seen, "GET"), count(&unasked, "")), (3, 0));
}

#[test]
fn a_node_that_dies_with_the_message_is_followed_by_the_next() {
    for (outcome, expected) in [(state("consumed"), "consumed"), (replay(), UNKNOWN)] {
        let (dies, seen) = node(None);
        let report = send(false, &[&dies, &node(outcome).0]);
        assert_eq!(report["status"], expected, "{report}");
        assert_eq!((count(&seen, "POST"), count(&seen, "GET")), (1, 3));
    }
    // An answer without an outcome is not a failure of the node.
    let mut reads = 0;
    let (slow, _) = server(move |line| {
        reads += usize::from(line.starts_with("GET"));
        match reads {
            0 => state("queued"),
            3 => Some((404, json!("not known"))),
            6 => state("consumed"),
            _ => None,
        }
    });
    assert_eq!(send(false, &[&slow, GONE])["posts"], 1);
}

#[test]
fn a_message_that_a_node_already_holds_is_asked_for_there() {
    let mut posts = 0;
    let (holds, _) = server(move |line| {
        posts += usize::from(line.starts_with("POST"));
        match (line.starts_with("POST"), posts) {
            (true, 1) => None,
            (true, _) => error(400, "DUPLICATE_MESSAGE", "queued", &[]),
            _ => state("consumed"),
        }
    });
    let outcome = send(false, &[&holds, GONE]);
    assert_eq!((&outcome["status"], &outcome["posts"]), (&json!("consumed"), &json!(3)));
}

#[test]
fn a_producer_that_cannot_be_reached_is_followed_by_the_next_address() {
    let (producer, _) = node(state("consumed"));
    let mut posts = 0;
    let (entry, _) = server(move |_| {
        posts += 1;
        let named = if posts < 3 { GONE } else { &producer };
        error(400, "WRONG_PRODUCER", "Resend", &[named])
    });
    let outcome = send(false, &[&entry, GONE]);
    assert_eq!(outcome["status"], "consumed", "{outcome}");
}

#[test]
fn a_plain_producer_of_an_https_node_is_a_failed_attempt() {
    let (entry, _) = server(|_| error(400, "WRONG_PRODUCER", "", &["http://producer.test:80"]));
    let (good, _) = node(state("consumed"));
    let mut origins = Vec::new();
    let mut connect = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
        origins.push(origin.to_owned());
        let address = if origin == "https://entry.test" { &entry } else { &good };
        Ok(Box::new(TcpStream::connect(address.strip_prefix("http://").unwrap())?))
    };
    let list = "https://entry.test,https://good.test";
    let outcome =
        submit_external_through(&mut connect, list, None, None, b"msg", HASH, now() + 60).unwrap();
    assert_eq!(outcome["status"], "consumed");
    assert_eq!(origins, ["https://entry.test", "https://good.test", "https://good.test"]);
}

/// A host that drops the packets of a new connection, as a full queue of
/// connections does.
#[test]
fn a_silent_host_is_left_within_the_time_limit() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let silent = listener.local_addr().unwrap();
    let mut held = Vec::new();
    while let Ok(stream) = TcpStream::connect_timeout(&silent, Duration::from_millis(500)) {
        held.push(stream);
    }
    let started = Instant::now();
    let outcome = send(false, &[&format!("http://{silent}"), &node(state("consumed")).0]);
    assert_eq!(outcome["status"], "consumed");
    assert!(started.elapsed() < IO_TIMEOUT + Duration::from_secs(5), "{:?}", started.elapsed());
}

#[test]
fn a_status_of_several_nodes_is_the_best_known_one() {
    let unknown = || Some((404, json!("not known")));
    for (answers, expected) in [
        ([unknown(), state("queued"), state("consumed")], "consumed"),
        ([replay(), state("queued"), unknown()], "queued"),
        ([unknown(), replay(), None], UNKNOWN),
    ] {
        let list = answers.map(|answer| server(move |_| answer.clone()).0).join(",");
        let report = message_status(&format!("{GONE},{list}"), None, HASH).unwrap();
        assert_eq!(report["status"], expected, "{report}");
        assert_eq!(report["advice"] == UNKNOWN_ADVICE, expected == UNKNOWN);
    }
    let (one, _) = server(|_| replay());
    assert_eq!(message_status(&one, None, HASH).unwrap()["status"], "failed");
    assert!(message_status(&format!("{GONE},{GONE}"), None, HASH).is_err());
}

const QUERY: (&str, &str, Option<&[u8]>) = ("POST", "/graphql", Some(b"{\"query\":\"{ info }\"}"));
const ACCOUNT: (&str, &str, Option<&[u8]>) = ("GET", "/v2/account?account_id=01", None);

/// A Block Manager with these HTTP statuses that names itself in its answers.
fn manager(name: &'static str, ready: u16, account: u16, query: u16) -> (String, Seen) {
    server(move |line| {
        let status = match line {
            "GET /v2/readiness" => ready,
            "POST /graphql" => query,
            _ => account,
        };
        Some((status, json!({ "from": name })))
    })
}

#[test]
fn a_read_goes_to_the_first_block_manager_that_answers_it() {
    for through in [false, true] {
        for (method, path, body) in [QUERY, ACCOUNT] {
            let mut connect = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
                Ok(Box::new(TcpStream::connect(origin.strip_prefix("http://").unwrap())?))
            };
            let connect: Option<&mut Connect> = if through { Some(&mut connect) } else { None };
            // The first one stands still but still answers with its old data.
            let (frozen, seen) = manager("frozen", 503, 200, 200);
            let (good, _) = manager("good", 200, 200, 200);
            let list = format!("{frozen},{good}");
            let (answer, from) = bm_request(connect, &list, method, path, body).unwrap();
            assert_eq!((&answer["body"]["from"], &from), (&json!("good"), &good));
            let seen = seen.lock().unwrap();
            assert_eq!(seen.as_slice(), [("GET /v2/readiness".to_owned(), String::new())]);
        }
    }
}

#[test]
fn a_ready_block_manager_whose_read_fails_is_left_for_this_call() {
    for failure in [429, 502] {
        let (first, seen) = manager("first", 200, 200, failure);
        let (good, _) = manager("good", 200, 200, 200);
        let list = format!("{first},{good}");
        let (method, path, body) = QUERY;
        let (answer, from) = bm_request(None, &list, method, path, body).unwrap();
        assert_eq!((&answer["body"]["from"], &from), (&json!("good"), &good));
        assert_eq!((count(&seen, "GET /v2/readiness"), count(&seen, "POST /graphql")), (1, 1));
        // Its other reads still count, and the next call begins with it again.
        let (method, path, body) = ACCOUNT;
        assert_eq!(bm_request(None, &list, method, path, body).unwrap().1, first);
    }
}

#[test]
fn a_read_passes_over_each_block_manager_that_is_down() {
    for down in 0..3 {
        let managers = [(); 3].map(|()| manager("good", 200, 200, 200));
        let mut list = managers.each_ref().map(|(address, _)| address.as_str());
        list[down] = GONE;
        for (method, path, body) in [QUERY, ACCOUNT] {
            let (answer, from) = bm_request(None, &list.join(","), method, path, body).unwrap();
            assert_eq!(answer["http_status"], 200);
            assert_eq!(from, list[usize::from(down == 0)]);
        }
    }
    let (method, path, body) = QUERY;
    let failure = bm_request(None, GONE, method, path, body).unwrap_err();
    assert!(failure.contains(GONE) && !failure.contains(UNKNOWN_ADVICE), "{failure}");
    // The only one is asked for the read itself; an answer of `404` is an answer.
    let (only, seen) = manager("only", 503, 404, 200);
    let (method, path, body) = ACCOUNT;
    assert_eq!(bm_request(None, &only, method, path, body).unwrap().0["http_status"], 404);
    assert_eq!(count(&seen, ""), 1);
}

/// The nodes of a listed network require a token: its first Block Manager does
/// not answer, the second one gives the token, and the same bytes go again.
#[test]
fn a_node_that_requires_a_token_gets_one_of_the_network() {
    let (bm, tokens) =
        server(|_| Some((200, json!({"bm_auth_token": base64(&[0x5a; 124]), "ttl_ms": 60000}))));
    let mut posts = 0;
    let (node, seen) = server(move |line| {
        posts += u32::from(line.starts_with("POST"));
        match (line.starts_with("POST"), posts) {
            (true, 1) => error(200, "BM_TOKEN_REQUIRED", "no token", &[]),
            (true, _) => state("queued"),
            _ => state("consumed"),
        }
    });
    let (nodes, managers) = network_endpoints("shellnet").unwrap();
    let (dead, answering) = managers.split_once(',').unwrap();
    let mut connect = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
        let to = match origin.strip_suffix(":443").unwrap_or(origin) {
            origin if origin == dead => GONE,
            origin if origin == answering => &bm,
            _ => &node,
        };
        Ok(Box::new(TcpStream::connect(to.strip_prefix("http://").unwrap())?))
    };
    let outcome =
        submit_external_through(&mut connect, nodes, None, None, b"msg", HASH, now() + 60).unwrap();
    assert_eq!((&outcome["status"], &outcome["posts"]), (&json!("consumed"), &json!(2)));
    assert_eq!(count(&tokens, "GET /v2/avm/bm_token"), 1);
    let seen = seen.lock().unwrap();
    let sent = [0, 1].map(|post| serde_json::from_str::<Value>(&seen[post].1).unwrap());
    assert_eq!(sent[0][0]["body"], sent[1][0]["body"]);
    assert!(sent[0][0]["bm_auth_token"].is_null() && sent[1][0]["bm_auth_token"].is_string());
}

/// A send to the nodes of shellnet: `node` stands for each of them, and
/// `managers` for its Block Managers in the order of the list.
fn send_to_shellnet(hash: [u8; 32], node: &str, managers: [&str; 2]) -> Value {
    let (nodes, listed) = network_endpoints("shellnet").unwrap();
    let mut connect = |origin: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
        let origin = origin.strip_suffix(":443").unwrap_or(origin);
        let manager = listed.split(',').position(|listed| listed == origin);
        let to = manager.map_or(node, |at| managers[at]);
        Ok(Box::new(TcpStream::connect(to.strip_prefix("http://").unwrap())?))
    };
    submit_external_through(&mut connect, nodes, None, None, b"msg", hash, now() + 60).unwrap()
}

/// A Block Manager whose blocks are 45 seconds old unless `ready`, and which
/// gives this token either way.
fn token_manager(ready: bool, token: &'static str) -> (String, Seen) {
    server(move |line| match line {
        "GET /v2/readiness" if ready => Some((200, json!("ready = true, diff = 300, now = 9"))),
        "GET /v2/readiness" => Some((503, json!("ready = false, diff = 45000, now = 9"))),
        _ => Some((200, json!({ "bm_auth_token": token }))),
    })
}

/// A node that takes only a message with this token.
fn token_node(good: &'static str) -> (String, Seen) {
    let mut posts = 0;
    server(move |line| {
        posts += usize::from(line.starts_with("POST"));
        match (line.starts_with("POST"), posts) {
            (false, _) => state("consumed"),
            (true, 1) => error(200, "BM_TOKEN_REQUIRED", "no token", &[]),
            (true, 2) if good == "second" => error(200, "INVALID_BM_TOKEN", "refused", &[]),
            _ => state("queued"),
        }
    })
}

fn tokens_sent(seen: &Seen) -> Vec<Value> {
    let seen = seen.lock().unwrap();
    let posts = seen.iter().filter(|(line, _)| line.starts_with("POST"));
    posts
        .map(|(_, body)| serde_json::from_str::<Value>(body).unwrap()[0]["bm_auth_token"].clone())
        .collect()
}

#[test]
fn a_refused_token_is_followed_by_that_of_the_next_block_manager() {
    let (node, seen) = token_node("second");
    let managers = [token_manager(true, "one").0, token_manager(true, "two").0];
    let outcome = send_to_shellnet(HASH, &node, managers.each_ref().map(String::as_str));
    assert_eq!(outcome["status"], "consumed", "{outcome}");
    assert_eq!(tokens_sent(&seen), [Value::Null, json!("one"), json!("two")]);
}

#[test]
fn a_token_comes_only_from_a_ready_block_manager() {
    let (node, seen) = token_node("first");
    let (behind, asked) = token_manager(false, "old");
    let outcome = send_to_shellnet(HASH, &node, [&behind, &token_manager(true, "new").0]);
    assert_eq!(outcome["status"], "consumed", "{outcome}");
    assert_eq!(tokens_sent(&seen), [Value::Null, json!("new")]);
    assert_eq!((count(&asked, "GET /v2/readiness"), count(&asked, "")), (1, 1));
}

/// The message hash chooses the first one, and the outcome tells why none gave
/// a token.
#[test]
fn the_failures_of_all_block_managers_are_told_in_the_order_of_the_message() {
    let (node, _) = server(|_| {
        Some((200, json!({"result": null, "error": {"code": "BM_TOKEN_REQUIRED", "message": ""}})))
    });
    let (behind, _) = token_manager(false, "old");
    let hosts = ["https://shellnet.ackinacki.org/", "https://shellnet1.ackinacki.org/"];
    for (byte, order) in [(0, [0, 1]), (1, [1, 0])] {
        let mut hash = HASH;
        hash[0] = byte;
        let outcome = send_to_shellnet(hash, &node, [GONE, &behind]);
        assert_eq!(outcome["status"], "refused", "{outcome}");
        let advice = outcome["advice"].as_str().unwrap();
        let [first, second] = order.map(|at: usize| advice.find(hosts[at]).unwrap());
        assert!(first < second, "{advice}");
        assert!(advice.contains("diff = 45000"), "{advice}");
    }
}

/// The only Block Manager of a network is asked too whether its blocks are
/// fresh, before each read.
#[test]
fn the_only_block_manager_of_a_network_must_be_ready() {
    let (_, managers) = network_endpoints("mainnet").unwrap();
    assert!(!managers.contains(','));
    for (method, path, body) in [QUERY, ACCOUNT] {
        for ready in [false, true] {
            let (bm, seen) = token_manager(ready, "");
            let mut connect = |_: &str, _: Instant| -> std::io::Result<Box<dyn Connection>> {
                Ok(Box::new(TcpStream::connect(bm.strip_prefix("http://").unwrap())?))
            };
            let answer = bm_request(Some(&mut connect), managers, method, path, body);
            assert_eq!(count(&seen, "GET /v2/readiness"), 1);
            assert_eq!(count(&seen, ""), 1 + usize::from(ready));
            match answer {
                Ok((answer, from)) => {
                    assert_eq!(
                        (ready, &answer["http_status"], &*from),
                        (true, &json!(200), managers)
                    );
                }
                Err(failure) => {
                    assert!(!ready && failure.contains(managers), "{failure}");
                    assert!(failure.contains("diff = 45000"), "{failure}");
                }
            }
        }
    }
}

/// An address with a path before the route of the messages.
#[test]
fn a_lost_answer_of_an_address_with_a_path_leaves_the_outcome_unknown() {
    let (cut, _) = server(|_| None);
    let cut = format!("{cut}/gateway");
    let failure = submit_external(&cut, None, None, b"msg", HASH, now() + 60).unwrap_err();
    assert!(failure.contains(UNKNOWN_ADVICE), "{failure}");
    assert_eq!(send(false, &[&cut, &node(replay()).0])["status"], UNKNOWN);
}

#[test]
fn a_node_that_names_no_producer_is_followed_by_the_next() {
    for code in REDIRECTS {
        let (lost, seen) = server(move |_| error(400, code, "Resend", &[]));
        let outcome = send(false, &[&lost, &node(state("consumed")).0]);
        assert_eq!((&outcome["status"], &outcome["posts"]), (&json!("consumed"), &json!(2)));
        assert_eq!(count(&seen, "POST"), 1);
        // The node did not take the message: a refusal stays clear.
        assert_eq!(send(false, &[&lost, &node(replay()).0])["status"], "failed");
        assert_eq!(send(false, &[&lost])["status"], "refused");
    }
}

#[test]
fn a_host_without_the_route_is_followed_by_the_next_node() {
    for status in [403, 404] {
        let (front, _) = server(move |_| Some((status, json!("not here"))));
        let outcome = send(false, &[&front, &node(state("consumed")).0]);
        assert_eq!((&outcome["status"], &outcome["posts"]), (&json!("consumed"), &json!(2)));
        assert_eq!(send(false, &[&front, &node(replay()).0])["status"], UNKNOWN);
        assert_eq!(send(false, &[&front])["posts"], 1);
    }
    for status in [401, 413] {
        let (front, _) = server(move |_| Some((status, json!("no"))));
        let (other, unasked) = node(state("consumed"));
        let outcome = send(false, &[&front, &other]);
        assert_eq!((&outcome["status"], &outcome["posts"]), (&json!(UNKNOWN), &json!(1)));
        assert_eq!(count(&unasked, ""), 0);
    }
}

#[test]
fn a_busy_node_is_left_after_one_attempt_when_there_is_another() {
    for (status, code) in [(429, "RATE_EXCEEDED"), (503, "TOO_MANY_LARGE_REQUESTS")] {
        for message in ["busy", "retry after 20 ms"] {
            let (busy, seen) = server(move |_| error(status, code, message, &[]));
            let outcome = send(false, &[&busy, &node(state("consumed")).0]);
            assert_eq!(outcome["status"], "consumed", "{outcome}");
            assert_eq!(count(&seen, "POST"), 1);
            assert_eq!(send(false, &[&busy, &node(replay()).0])["status"], "failed");
        }
        // The only one gets the message again.
        let mut posts = 0;
        let (only, _) = server(move |line| {
            posts += usize::from(line.starts_with("POST"));
            match (line.starts_with("POST"), posts) {
                (true, 1 | 2) => error(status, code, "retry after 20 ms", &[]),
                (true, _) => state("queued"),
                _ => state("consumed"),
            }
        });
        assert_eq!(send(false, &[&only])["posts"], 3);
    }
}

#[test]
fn each_round_of_the_list_ends_with_a_pause() {
    let (front, _) = server(|_| Some((502, json!("Bad Gateway"))));
    let mut posts = 0;
    let (late, _) = server(move |line| {
        posts += usize::from(line.starts_with("POST"));
        match (line.starts_with("POST"), posts) {
            (true, 1) => Some((502, json!("Bad Gateway"))),
            (true, _) => state("queued"),
            _ => state("consumed"),
        }
    });
    let started = Instant::now();
    let outcome = send(false, &[&front, &late]);
    assert_eq!((&outcome["status"], &outcome["posts"]), (&json!("consumed"), &json!(4)));
    assert!(started.elapsed() >= POLL_INTERVAL, "{:?}", started.elapsed());
}

#[test]
fn a_consumed_message_is_not_asked_for_at_the_other_nodes() {
    let (first, _) = node(state("consumed"));
    let (other, unasked) = node(state("queued"));
    let report = message_status(&format!("{first},{other}"), None, HASH).unwrap();
    assert_eq!((&report["status"], count(&unasked, "")), (&json!("consumed"), 0));
}

/// Every node leads to the same producer, so a busy one is asked again after
/// its pause and not through the other nodes.
#[test]
fn a_busy_producer_is_not_left_for_a_node_that_leads_back_to_it() {
    for (status, code) in [(429, "RATE_EXCEEDED"), (503, "TOO_MANY_LARGE_REQUESTS")] {
        let mut posts = 0;
        let (producer, asked) = server(move |line| {
            posts += usize::from(line.starts_with("POST"));
            match (line.starts_with("POST"), posts) {
                (true, 1..=3) => error(status, code, "retry after 20 ms", &[]),
                (true, _) => state("queued"),
                _ => state("consumed"),
            }
        });
        let nodes = [(); 3].map(|()| {
            let producer = producer.clone();
            server(move |_| error(400, "WRONG_PRODUCER", "Resend", &[&producer]))
        });
        let outcome = send(false, &nodes.each_ref().map(|(address, _)| address.as_str()));
        assert_eq!(outcome["status"], "consumed", "{outcome}");
        assert_eq!(count(&asked, "POST"), 4);
        assert_eq!(nodes.each_ref().map(|(_, seen)| count(seen, "POST")), [1, 0, 0]);
    }
}

/// Nodes named by hand without a Block Manager: the refusal is the outcome.
#[test]
fn a_node_named_by_hand_that_requires_a_token_refuses_the_message() {
    let (node, seen) = server(|_| error(200, "BM_TOKEN_REQUIRED", "no token", &[]));
    let outcome = send(false, &[&node]);
    assert_eq!(outcome["status"], "refused");
    assert_eq!(outcome["error"]["code"], "BM_TOKEN_REQUIRED");
    assert_eq!(count(&seen, "POST"), 1);
}
