mod metrics;

use std::{
    collections::{BTreeMap, VecDeque},
    env,
    fs,
    io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::{Command, Stdio},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const VERSION: &str = env!("CARGO_PKG_VERSION");
const INTERVAL: Duration = Duration::from_secs(5);
const HISTORY_LIMIT: usize = 720;
const REQUEST_LIMIT: usize = 16 * 1024;
const BODY_LIMIT: usize = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const OFFLINE_AFTER: u64 = 20; // seconds without a sample => node considered offline
const MAX_NODES: usize = 512;

struct Node {
    history: VecDeque<String>,
    last_seen: u64,
}

type Store = Arc<Mutex<BTreeMap<String, Node>>>;

struct Manifest {
    sha256: String,
    size: u64,
    binary: Vec<u8>,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if !cfg!(target_os = "linux") {
        return Err("SMUX requires Linux procfs".into());
    }
    match env::var("SMUX_MODE").unwrap_or_else(|_| "hub".into()).as_str() {
        "agent" => run_agent(),
        "hub" | "" => run_hub(),
        other => Err(format!("unknown SMUX_MODE '{other}' (use 'hub' or 'agent')").into()),
    }
}

// --------------------------------------------------------------------------- //
// Agent mode: sample this machine, push to the hub over HTTPS via curl.
// --------------------------------------------------------------------------- //
fn run_agent() -> Result<(), Box<dyn std::error::Error>> {
    let hub = env::var("SMUX_HUB_URL")
        .map_err(|_| "SMUX_HUB_URL is required in agent mode")?
        .trim_end_matches('/')
        .to_string();
    let token = env::var("SMUX_TOKEN").map_err(|_| "SMUX_TOKEN is required in agent mode")?;
    let node = env::var("SMUX_NODE").ok().filter(|n| valid_node(n)).unwrap_or_else(hostname);
    let endpoint = format!("{hub}/api/ingest");
    eprintln!("SMUX agent '{node}' -> {endpoint} (v{VERSION})");

    let mut collector = metrics::Collector::default();
    loop {
        let sample = collector.sample();
        let body = format!("{{\"node\":{},\"sample\":{}}}", json_string(&node), sample);
        if let Err(error) = push(&endpoint, &token, &body) {
            eprintln!("push failed: {error}");
        }
        thread::sleep(INTERVAL);
    }
}

fn push(endpoint: &str, token: &str, body: &str) -> io::Result<()> {
    let mut child = Command::new("curl")
        .args([
            "-fsS",
            "--max-time", "10",
            "-X", "POST",
            "-H", &format!("Authorization: Bearer {token}"),
            "-H", "Content-Type: application/json",
            "--data-binary", "@-",
            endpoint,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    child.stdin.take().expect("stdin").write_all(body.as_bytes())?;
    let output = child.wait_with_output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "curl exited {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(())
}

// --------------------------------------------------------------------------- //
// Hub mode: serve dashboard + API, accept agent ingest, distribute the binary.
// --------------------------------------------------------------------------- //
fn run_hub() -> Result<(), Box<dyn std::error::Error>> {
    let address: SocketAddr = env::var("SMUX_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()?;
    if !address.ip().is_loopback() {
        return Err("SMUX_BIND must use a loopback address. Put nginx/TLS in front for remote access.".into());
    }
    let token = env::var("SMUX_INGEST_TOKEN").ok().filter(|t| !t.trim().is_empty());
    if token.is_none() {
        eprintln!("warning: SMUX_INGEST_TOKEN is unset; agent ingest is disabled");
    }
    let token = Arc::new(token);
    let manifest = Arc::new(load_manifest());
    let store: Store = Arc::new(Mutex::new(BTreeMap::new()));

    // Hub also acts as an agent for itself when SMUX_SELF_NODE is set.
    if let Some(self_node) = env::var("SMUX_SELF_NODE").ok().filter(|n| valid_node(n)) {
        let store = Arc::clone(&store);
        thread::Builder::new().name("self-sampler".into()).spawn(move || {
            let mut collector = metrics::Collector::default();
            loop {
                let sample = collector.sample();
                record(&store, &self_node, &sample, now_unix());
                thread::sleep(INTERVAL);
            }
        })?;
    }

    let listener = TcpListener::bind(address)?;
    for index in 0..8 {
        let listener = listener.try_clone()?;
        let store = Arc::clone(&store);
        let token = Arc::clone(&token);
        let manifest = Arc::clone(&manifest);
        thread::Builder::new()
            .name(format!("http-{index}"))
            .spawn(move || serve(listener, &store, &token, &manifest))?;
    }
    eprintln!("SMUX hub v{VERSION} listening on {}", listener.local_addr()?);
    serve(listener, &store, &token, &manifest);
    Ok(())
}

fn serve(listener: TcpListener, store: &Store, token: &Arc<Option<String>>, manifest: &Arc<Manifest>) {
    for connection in listener.incoming() {
        match connection {
            Ok(mut stream) => {
                let _ = handle(&mut stream, store, token, manifest);
            }
            Err(error) => {
                eprintln!("HTTP accept: {error}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

struct Request {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

fn handle(
    stream: &mut TcpStream,
    store: &Store,
    token: &Option<String>,
    manifest: &Manifest,
) -> io::Result<()> {
    stream.set_write_timeout(Some(REQUEST_TIMEOUT))?;
    let request = match read_request(stream)? {
        Some(request) => request,
        None => return Ok(()),
    };

    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => send(stream, "200 OK", "text/html", include_bytes!("../web/index.html")),
        ("GET", "/app.css") => send(stream, "200 OK", "text/css", include_bytes!("../web/app.css")),
        ("GET", "/app.js") => send(stream, "200 OK", "text/javascript", include_bytes!("../web/app.js")),
        ("GET", "/healthz") => send(stream, "200 OK", "text/plain", b"ok\n"),
        ("GET", "/api/nodes") => {
            let body = nodes_json(store);
            send(stream, "200 OK", "application/json", body.as_bytes())
        }
        ("GET", "/agent/manifest") => {
            let body = format!(
                "{{\"version\":{},\"sha256\":{},\"size\":{}}}",
                json_string(VERSION),
                json_string(&manifest.sha256),
                manifest.size
            );
            send(stream, "200 OK", "application/json", body.as_bytes())
        }
        ("GET", "/agent/smux") => send_binary(stream, &manifest.binary),
        ("GET", "/agent/install.sh") => {
            send(stream, "200 OK", "text/x-shellscript", include_bytes!("../deploy/install-agent.sh"))
        }
        ("POST", "/api/ingest") => ingest(stream, store, token, &request),
        ("GET", _) => send(stream, "404 Not Found", "text/plain", b"Not found"),
        _ => send(stream, "405 Method Not Allowed", "text/plain", b"Use GET"),
    }
}

fn ingest(stream: &mut TcpStream, store: &Store, token: &Option<String>, request: &Request) -> io::Result<()> {
    let token = match token {
        Some(token) => token,
        None => return send(stream, "503 Service Unavailable", "text/plain", b"Ingest disabled"),
    };
    let authorized = request
        .header("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(|supplied| constant_eq(supplied.trim().as_bytes(), token.as_bytes()))
        .unwrap_or(false);
    if !authorized {
        return send(stream, "401 Unauthorized", "text/plain", b"Bad token");
    }
    let body = std::str::from_utf8(&request.body).unwrap_or_default();
    let node = match extract_string(body, "node").filter(|n| valid_node(n)) {
        Some(node) => node,
        None => return send(stream, "400 Bad Request", "text/plain", b"Missing or invalid node"),
    };
    let sample = match extract_object(body, "sample") {
        Some(sample) => sample,
        None => return send(stream, "400 Bad Request", "text/plain", b"Missing sample"),
    };
    if !record(store, &node, &sample, now_unix()) {
        return send(stream, "429 Too Many Requests", "text/plain", b"Node limit reached");
    }
    send(stream, "204 No Content", "text/plain", b"")
}

fn record(store: &Store, node: &str, sample: &str, now: u64) -> bool {
    let mut map = store.lock().expect("store lock");
    if !map.contains_key(node) && map.len() >= MAX_NODES {
        return false;
    }
    let entry = map.entry(node.to_string()).or_insert_with(|| Node {
        history: VecDeque::with_capacity(HISTORY_LIMIT),
        last_seen: 0,
    });
    if entry.history.len() == HISTORY_LIMIT {
        entry.history.pop_front();
    }
    entry.history.push_back(sample.to_string());
    entry.last_seen = now;
    true
}

fn nodes_json(store: &Store) -> String {
    let now = now_unix();
    let map = store.lock().expect("store lock");
    let mut out = format!("{{\"now\":{now},\"nodes\":[");
    for (index, (name, node)) in map.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        let online = now.saturating_sub(node.last_seen) <= OFFLINE_AFTER;
        out.push_str(&format!(
            "{{\"id\":{0},\"name\":{0},\"lastSeen\":{1},\"online\":{2},\"history\":[",
            json_string(name),
            node.last_seen,
            online
        ));
        for (i, sample) in node.history.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(sample);
        }
        out.push_str("]}");
    }
    out.push_str("]}");
    out
}

// --------------------------------------------------------------------------- //
// HTTP plumbing
// --------------------------------------------------------------------------- //
fn read_request(stream: &mut TcpStream) -> io::Result<Option<Request>> {
    let mut buffer = Vec::with_capacity(2048);
    let mut chunk = [0_u8; 4096];
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let header_end = loop {
        if let Some(position) = find_subslice(&buffer, b"\r\n\r\n") {
            break position;
        }
        if buffer.len() > REQUEST_LIMIT {
            send(stream, "431 Request Header Fields Too Large", "text/plain", b"Headers too large")?;
            return Ok(None);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        stream.set_read_timeout(Some(remaining))?;
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            return Ok(None);
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let head = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next().unwrap_or_default().split_whitespace();
    let method = request_line.next().unwrap_or_default().to_string();
    let path = request_line.next().unwrap_or_default().to_string();
    let version = request_line.next().unwrap_or_default();
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") || request_line.next().is_some() {
        send(stream, "400 Bad Request", "text/plain", b"Invalid request")?;
        return Ok(None);
    }
    let path = path.split(['?', '#']).next().unwrap_or("").to_string();

    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_string(), value.trim().to_string()));
        }
    }

    let mut body = buffer.split_off(header_end + 4);
    let content_length: usize = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let content_length = content_length.min(BODY_LIMIT);
    while body.len() < content_length {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        stream.set_read_timeout(Some(remaining))?;
        let read = stream.read(&mut chunk)?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);

    Ok(Some(Request { method, path, headers, body }))
}

fn send(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\n\
         Connection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Content-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'none'\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)
}

fn send_binary(stream: &mut TcpStream, body: &[u8]) -> io::Result<()> {
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\
         Connection: close\r\nCache-Control: no-store\r\n\r\n",
        body.len()
    );
    stream.write_all(header.as_bytes())?;
    stream.write_all(body)
}

// --------------------------------------------------------------------------- //
// Helpers
// --------------------------------------------------------------------------- //
fn load_manifest() -> Manifest {
    let path = env::current_exe().ok();
    let binary = path.as_ref().and_then(|p| fs::read(p).ok()).unwrap_or_default();
    let size = binary.len() as u64;
    let sha256 = path
        .as_ref()
        .and_then(|p| Command::new("sha256sum").arg(p).output().ok())
        .filter(|out| out.status.success())
        .and_then(|out| {
            String::from_utf8(out.stdout)
                .ok()?
                .split_whitespace()
                .next()
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    Manifest { sha256, size, binary }
}

fn hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| valid_node(s))
        .or_else(|| {
            Command::new("hostname")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| valid_node(s))
        })
        .unwrap_or_else(|| "node".to_string())
}

fn valid_node(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn now_unix() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|window| window == needle)
}

fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn extract_string(body: &str, key: &str) -> Option<String> {
    let marker = format!("\"{key}\"");
    let start = body.find(&marker)? + marker.len();
    let rest = body[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                if let Some(next) = chars.next() {
                    out.push(match next {
                        'n' => '\n',
                        't' => '\t',
                        'r' => '\r',
                        other => other,
                    });
                }
            }
            '"' => return Some(out),
            other => out.push(other),
        }
    }
    None
}

fn extract_object(body: &str, key: &str) -> Option<String> {
    let marker = format!("\"{key}\"");
    let start = body.find(&marker)? + marker.len();
    let rest = body[start..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    if !rest.starts_with('{') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut depth = 0_i32;
    let mut in_string = false;
    let mut escaped = false;
    for (index, &byte) in bytes.iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(rest[..=index].to_string());
                }
            }
            _ => {}
        }
    }
    None
}
