//! Loopback HTTP transport. One request per connection; each worker owns its graph.
use mnemosyne_core::{GraphTools, Result};
use serde_json::{json, Map, Value};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

const MAX_HEADERS: u64 = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;
const TIMEOUT: Duration = Duration::from_secs(10);
const WORKERS: usize = 8;

#[derive(clap::Args)]
pub struct Start {
    /// Loopback IP address or localhost.
    #[arg(long, default_value = "127.0.0.1", value_parser = loopback)]
    host: IpAddr,
    /// Use 0 to let the OS select a free port.
    #[arg(long, default_value_t = 57832)]
    port: u16,
    /// Existing graph. Defaults to the local Mnemosyne database.
    #[arg(long)]
    pub db_path: Option<PathBuf>,
    /// Trusted executable for ask/chat, never selected by a request.
    #[arg(long)]
    model_command: Option<PathBuf>,
}

fn loopback(host: &str) -> Result<IpAddr, String> {
    if host.eq_ignore_ascii_case("localhost") {
        return Ok(Ipv4Addr::LOCALHOST.into());
    }
    host.parse()
        .ok()
        .filter(IpAddr::is_loopback)
        .ok_or_else(|| "expected a loopback IP address or localhost".into())
}

pub fn serve(options: Start) -> Result<()> {
    let listener = TcpListener::bind((options.host, options.port))?;
    let addr = listener.local_addr()?;
    // Open all connections before accepting requests. The OS accept queue provides backpressure.
    let open = || -> Result<GraphTools> {
        Ok(GraphTools::open(options.db_path.clone())?
            .with_answer_model(options.model_command.clone()))
    };
    let graph = open()?;
    let workers = (1..WORKERS).map(|_| open()).collect::<Result<Vec<_>>>()?;
    for graph in workers {
        let listener = listener.try_clone()?;
        thread::Builder::new().spawn(move || {
            if worker(listener, addr, graph).is_err() {
                eprintln!("HTTP worker stopped: accept failed");
            }
        })?;
    }
    eprintln!("Listening on http://{addr}");
    Ok(worker(listener, addr, graph)?)
}

fn worker(listener: TcpListener, addr: SocketAddr, graph: GraphTools) -> io::Result<()> {
    for stream in listener.incoming() {
        let mut stream = match stream {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::ConnectionReset
                ) =>
            {
                continue
            }
            other => other?,
        };
        let input = TimedInput(&stream, Instant::now() + TIMEOUT);
        let reply = match request(BufReader::new(input), addr) {
            Ok(req) => graph.http(req.method, &req.path, req.params, req.body),
            Err(reply) => reply,
        };
        // A client disconnect must not take a worker down.
        let _ = respond(&mut stream, reply);
    }
    Ok(())
}

// A per-syscall timeout alone lets a slow sender hold a worker indefinitely.
struct TimedInput<'a>(&'a TcpStream, Instant);

fn remaining(end: Instant) -> io::Result<Duration> {
    end.checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| io::ErrorKind::TimedOut.into())
}

impl Read for TimedInput<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.set_read_timeout(Some(remaining(self.1)?))?;
        self.0.read(buf)
    }
}

type Reply = (u16, Value);

fn error(status: u16, code: &str, message: &str) -> Reply {
    (
        status,
        json!({"error":code,"message":message,"status":status}),
    )
}

fn malformed() -> Reply {
    error(400, "PARSE_ERROR", "Invalid HTTP request")
}

fn read_error(err: io::Error) -> Reply {
    match err.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => {
            error(408, "REQUEST_TIMEOUT", "Request timed out")
        }
        _ => malformed(),
    }
}

#[derive(Debug)]
struct Request {
    method: &'static str,
    path: Vec<String>,
    params: Value,
    body: Value,
}

fn request(mut reader: impl BufRead, addr: SocketAddr) -> Result<Request, Reply> {
    let mut head = Vec::new();
    let mut limited = reader.by_ref().take(MAX_HEADERS);
    loop {
        let n = limited.read_until(b'\n', &mut head).map_err(read_error)?;
        if n == 0 {
            return Err(if limited.limit() == 0 {
                error(431, "HEADERS_TOO_LARGE", "Request headers too large")
            } else {
                malformed()
            });
        }
        if matches!(&head[head.len() - n..], b"\r\n" | b"\n") {
            break;
        }
    }
    let mut headers = [httparse::EMPTY_HEADER; 64];
    let mut req = httparse::Request::new(&mut headers);
    if req.parse(&head).map_err(|_| malformed())? != httparse::Status::Complete(head.len()) {
        return Err(malformed());
    }
    let length = validate_headers(req.headers, addr)?;
    let method = match req.method {
        Some("GET") => "GET",
        Some("POST") => "POST",
        Some("PUT") => "PUT",
        Some("DELETE") => "DELETE",
        _ => return Err(error(405, "METHOD_NOT_ALLOWED", "Method not allowed")),
    };
    let target = req.path.ok_or_else(malformed)?;
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let path = path
        .trim_end_matches('/')
        .strip_prefix("/api/v1/")
        .filter(|s| !s.starts_with('/') && !s.contains("//"))
        .ok_or_else(|| error(404, "NOT_FOUND", "Not found"))?
        .split('/')
        .map(|s| decode(s, false))
        .collect::<Result<Vec<_>, _>>()?;
    let mut params = Map::new();
    for (key, value) in query.split('&').filter_map(|s| s.split_once('=')) {
        if !value.is_empty() {
            params
                .entry(decode(key, true)?)
                .or_insert(Value::String(decode(value, true)?));
        }
    }
    let body = if matches!(method, "POST" | "PUT") && length != 0 {
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).map_err(read_error)?;
        let value: Value = serde_json::from_slice(&bytes)
            .map_err(|_| error(400, "PARSE_ERROR", "Invalid JSON"))?;
        if !value.is_object() {
            return Err(error(400, "PARSE_ERROR", "Expected a JSON object"));
        }
        value
    } else {
        json!({})
    };
    Ok(Request {
        method,
        path,
        params: Value::Object(params),
        body,
    })
}

fn validate_headers(headers: &[httparse::Header<'_>], addr: SocketAddr) -> Result<usize, Reply> {
    let mut length = None;
    let mut host = None;
    let mut origin = None;
    let forbidden = || error(403, "FORBIDDEN", "Expected a local, same-origin request");
    for h in headers {
        if h.name.eq_ignore_ascii_case("Host") {
            if host.replace(h.value).is_some() {
                return Err(forbidden());
            }
        } else if h.name.eq_ignore_ascii_case("Origin") {
            if origin.replace(h.value).is_some() {
                return Err(forbidden());
            }
        } else if h.name.eq_ignore_ascii_case("Sec-Fetch-Site") {
            if !matches!(h.value, b"same-origin" | b"none") {
                return Err(forbidden());
            }
        } else if h.name.eq_ignore_ascii_case("Transfer-Encoding") {
            return Err(malformed());
        } else if h.name.eq_ignore_ascii_case("Content-Length") {
            if length.is_some() || h.value.is_empty() || !h.value.iter().all(u8::is_ascii_digit) {
                return Err(malformed());
            }
            let n = std::str::from_utf8(h.value)
                .unwrap()
                .parse::<usize>()
                .unwrap_or(usize::MAX);
            if n > MAX_BODY {
                return Err(error(
                    413,
                    "PAYLOAD_TOO_LARGE",
                    "Request body exceeds 65536 bytes",
                ));
            }
            length = Some(n);
        }
    }
    let host = std::str::from_utf8(host.ok_or_else(forbidden)?).map_err(|_| forbidden())?;
    let local = host.parse::<SocketAddr>().ok() == Some(addr)
        || host.eq_ignore_ascii_case(&format!("localhost:{}", addr.port()))
        || (addr.port() == 80
            && (host.eq_ignore_ascii_case("localhost")
                || host == addr.to_string().trim_end_matches(":80")));
    if !local {
        return Err(forbidden());
    }
    if origin.is_some_and(|o| !o.eq_ignore_ascii_case(format!("http://{host}").as_bytes())) {
        return Err(forbidden());
    }
    Ok(length.unwrap_or(0))
}

fn decode(s: &str, query: bool) -> Result<String, Reply> {
    let mut bytes = s.bytes();
    let mut out = Vec::with_capacity(s.len());
    let hex = |b: u8| (b as char).to_digit(16).ok_or_else(malformed);
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' if query => b' ',
            b'%' => {
                (hex(bytes.next().ok_or_else(malformed)?)? * 16
                    + hex(bytes.next().ok_or_else(malformed)?)?) as u8
            }
            _ => b,
        });
    }
    String::from_utf8(out).map_err(|_| malformed())
}

fn respond(stream: &mut TcpStream, (status, body): Reply) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "",
    };
    let payload = serde_json::to_vec(&body)?;
    let allow = if status == 405 {
        "Allow: GET, POST, PUT, DELETE\r\n"
    } else {
        ""
    };
    let header = format!("HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n{allow}\r\n", payload.len());
    let end = Instant::now() + TIMEOUT;
    for mut bytes in [header.as_bytes(), &payload[..]] {
        while !bytes.is_empty() {
            stream.set_write_timeout(Some(remaining(end)?))?;
            let n = stream.write(bytes)?;
            if n == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            bytes = &bytes[n..];
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> Result<Request, Reply> {
        request(raw.as_bytes(), "127.0.0.1:57832".parse().unwrap())
    }

    #[test]
    fn decodes_components_before_dispatch_without_changing_scope() {
        let req = parse("DELETE /api/v1/chat/sessions/a%2Fb+c/?scope_id=&scope_id=%EA%B0%80+foo&scope_id=other HTTP/1.1\r\nHost: localhost:57832\r\nOrigin: http://localhost:57832\r\n\r\n").unwrap();
        assert_eq!(req.method, "DELETE");
        assert_eq!(req.path, ["chat", "sessions", "a/b+c"]);
        assert_eq!(req.params, json!({"scope_id":"가 foo"}));
        assert_eq!(req.body, json!({}));
    }

    #[test]
    fn rejects_rebinding_and_cross_origin_writes() {
        for host in ["0.0.0.0", "::", "example.org", "192.168.1.1"] {
            assert!(loopback(host).is_err());
        }
        for headers in [
            "",
            "Host: evil.test:57832\r\n",
            "Host: localhost:57832\r\nOrigin: null\r\n",
            "Host: localhost:57832\r\nOrigin: http://localhost:57833\r\n",
            "Host: localhost:57832\r\nHost: evil.test\r\n",
            "Host: localhost:57832\r\nSec-Fetch-Site: cross-site\r\n",
        ] {
            let err =
                parse(&format!("POST /api/v1/entities HTTP/1.1\r\n{headers}\r\n")).unwrap_err();
            assert_eq!(err.0, 403);
        }
    }

    #[test]
    fn response_has_exact_utf8_length_and_no_cors() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        client.set_read_timeout(Some(TIMEOUT)).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let body = json!({"name":"가"});
        respond(&mut server, (201, body.clone())).unwrap();
        drop(server);
        let mut wire = String::new();
        client.read_to_string(&mut wire).unwrap();
        let (headers, payload) = wire.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 201 Created\r\n"));
        assert!(headers.contains(&format!("Content-Length: {}\r\n", payload.len())));
        assert!(!headers.to_ascii_lowercase().contains("access-control-"));
        assert_eq!(serde_json::from_str::<Value>(payload).unwrap(), body);
    }

    #[test]
    fn validates_framing_and_json_before_dispatch() {
        let put = |tail: &str| {
            parse(&format!(
                "PUT /api/v1/entities/a HTTP/1.1\r\nHost: 127.0.0.1:57832\r\n{tail}"
            ))
        };
        assert_eq!(
            put("Content-Length: 9\r\n\r\n{\"a\":\"x\"}").unwrap().body,
            json!({"a":"x"})
        );
        let (status, body) = put("Content-Length: 65537\r\n\r\n").unwrap_err();
        assert_eq!(status, 413);
        assert_eq!(body["error"], "PAYLOAD_TOO_LARGE");
        for tail in [
            "Content-Length: -1\r\n\r\n",
            "Content-Length: 0\r\nContent-Length: 2\r\n\r\n{}",
            "Transfer-Encoding: chunked\r\n\r\n",
            "Content-Length: 2\r\n\r\n{",
            "Content-Length: 2\r\n\r\nxx",
            "Content-Length: 2\r\n\r\n[]",
        ] {
            let (status, body) = put(tail).unwrap_err();
            assert_eq!(status, 400);
            assert_eq!(body["error"], "PARSE_ERROR");
        }
    }
}
