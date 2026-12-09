mod metrics;

use std::{
    collections::VecDeque,
    env, io::{self, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_secs(5);
const HISTORY_LIMIT: usize = 720;
const REQUEST_LIMIT: usize = 8192;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
type History = Arc<Mutex<VecDeque<String>>>;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if !cfg!(target_os = "linux") {
        return Err("SMUX requires Linux procfs".into());
    }
    let address: SocketAddr = env::var("SMUX_BIND")
        .unwrap_or_else(|_| "127.0.0.1:8080".into())
        .parse()?;
    if !address.ip().is_loopback() {
        return Err("SMUX_BIND must use a loopback address. Use a reverse proxy for remote access.".into());
    }
    let listener = TcpListener::bind(address)?;
    let history = Arc::new(Mutex::new(VecDeque::with_capacity(HISTORY_LIMIT)));
    let samples = Arc::clone(&history);
    thread::Builder::new().name("sampler".into()).spawn(move || {
        let mut collector = metrics::Collector::default();
        loop {
            let sample = collector.sample();
            {
                let mut samples = samples.lock().expect("history lock");
                if samples.len() == HISTORY_LIMIT {
                    samples.pop_front();
                }
                samples.push_back(sample);
            }
            thread::sleep(INTERVAL);
        }
    })?;

    // A fixed pool bounds concurrent connections and thread memory.
    for index in 0..3 {
        let listener = listener.try_clone()?;
        let history = Arc::clone(&history);
        thread::Builder::new().name(format!("http-{index}"))
            .spawn(move || serve(listener, &history))?;
    }
    eprintln!("SMUX listening on {}", listener.local_addr()?);
    serve(listener, &history);
    Ok(())
}

fn serve(listener: TcpListener, history: &History) {
    for connection in listener.incoming() {
        match connection {
            Ok(mut stream) => {
                let _ = handle(&mut stream, history);
            }
            Err(error) => {
                eprintln!("HTTP accept: {error}");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

fn handle(stream: &mut TcpStream, history: &History) -> io::Result<()> {
    stream.set_write_timeout(Some(REQUEST_TIMEOUT))?;
    let mut buffer = [0_u8; REQUEST_LIMIT];
    let mut length = 0;
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        stream.set_read_timeout(Some(remaining))?;
        let read = stream.read(&mut buffer[length..])?;
        if read == 0 {
            return Ok(());
        }
        length += read;
        if buffer[..length].windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
        if length == buffer.len() {
            return respond(stream, "431 Request Header Fields Too Large", "text/plain", "Headers too large");
        }
    }

    let request = std::str::from_utf8(&buffer[..length]).unwrap_or_default();
    let mut fields = request.lines().next().unwrap_or_default().split_whitespace();
    let (method, path, version) = (fields.next(), fields.next(), fields.next());
    if !matches!(version, Some("HTTP/1.0" | "HTTP/1.1")) || fields.next().is_some() {
        return respond(stream, "400 Bad Request", "text/plain", "Invalid request");
    }
    if method != Some("GET") {
        return respond(stream, "405 Method Not Allowed", "text/plain", "Use GET");
    }

    let (content_type, content) = match path {
        Some("/") => ("text/html", include_str!("../web/index.html")),
        Some("/app.css") => ("text/css", include_str!("../web/app.css")),
        Some("/app.js") => ("text/javascript", include_str!("../web/app.js")),
        Some("/healthz") => ("text/plain", "ok\n"),
        Some("/api/samples") => {
            let body = {
                let history = history.lock().expect("history lock");
                let mut body = String::from("[");
                for (index, sample) in history.iter().enumerate() {
                    if index > 0 {
                        body.push(',');
                    }
                    body.push_str(sample);
                }
                body.push(']');
                body
            };
            return respond(stream, "200 OK", "application/json", &body);
        }
        _ => return respond(stream, "404 Not Found", "text/plain", "Not found"),
    };
    respond(stream, "200 OK", content_type, content)
}

fn respond(stream: &mut TcpStream, status: &str, content_type: &str, body: &str) -> io::Result<()> {
    write!(stream, "HTTP/1.1 {status}\r\nContent-Type: {content_type}; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: default-src 'self'; frame-ancestors 'none'; base-uri 'none'\r\n\r\n", body.len())?;
    stream.write_all(body.as_bytes())
}
