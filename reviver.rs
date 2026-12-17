use std::env;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Splits an `http://host[:port][/path]` URL into a `host:port` authority and a request path.
/// Only plain HTTP is supported because TLS requires a third-party crate.
fn parse_http_url(url: &str) -> Result<(String, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("only http:// URLs are supported: {}", url))?;

    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };

    if authority.is_empty() {
        return Err("missing host in URL".to_string());
    }

    let authority = if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{}:80", authority)
    };

    Ok((authority, path.to_string()))
}

/// Sends one HEAD-free GET request and returns the HTTP status line from the response.
fn ping(authority: &str, path: &str, timeout: Duration) -> Result<String, String> {
    let addr = authority
        .to_socket_addrs()
        .map_err(|e| format!("resolve {}: {}", authority, e))?
        .next()
        .ok_or_else(|| format!("no address found for {}", authority))?;

    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|e| format!("connect {}: {}", authority, e))?;

    // Timeouts are best-effort; failure to set them is ignored.
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let request = format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: keepalive/1.0\r\nConnection: close\r\n\r\n",
        path, authority
    );
    stream
        .write_all(request.as_bytes())
        .map_err(|e| format!("write request: {}", e))?;

    let mut buf = [0u8; 512];
    let n = stream
        .read(&mut buf)
        .map_err(|e| format!("read response: {}", e))?;

    let text = String::from_utf8_lossy(&buf[..n]);
    let status_line = text.lines().next().unwrap_or("").to_string();
    if status_line.is_empty() {
        return Err("empty response".to_string());
    }
    Ok(status_line)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn main() {
    // RENDER_URL: full http:// URL of the service to keep awake.
    let url = env::var("RENDER_URL")
        .unwrap_or_else(|_| "http://127.0.0.1:10000/".to_string());

    // KEEPALIVE_INTERVAL_SECS: seconds between pings (default 600 = 10 minutes).
    let interval_secs: u64 = env::var("KEEPALIVE_INTERVAL_SECS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(600);

    // KEEPALIVE_ITERATIONS: number of pings before exiting; 0 means run forever.
    let iterations: u64 = env::var("KEEPALIVE_ITERATIONS")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);

    let timeout = Duration::from_secs(10);

    let (authority, path) = match parse_http_url(&url) {
        Ok(parts) => parts,
        Err(e) => {
            eprintln!("invalid RENDER_URL: {}", e);
            std::process::exit(1);
        }
    };

    println!(
        "keepalive started: url={} interval={}s",
        url, interval_secs
    );

    let mut count: u64 = 0;
    loop {
        count += 1;
        match ping(&authority, &path, timeout) {
            Ok(status) => println!("[{}] ping #{} ok: {}", unix_now(), count, status),
            Err(e) => eprintln!("[{}] ping #{} failed: {}", unix_now(), count, e),
        }

        if iterations > 0 && count >= iterations {
            println!("keepalive finished after {} pings", count);
            break;
        }

        thread::sleep(Duration::from_secs(interval_secs));
    }
}
