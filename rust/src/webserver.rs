//! Static landing-page server (std-only HTTP/1.1).
//! Serves the Rust rewrite of `web/` from `rust/webroot/`, embedded at build
//! time via `build.rs` (`OUT_DIR/webroot.rs` provides `asset_for(path)`).

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

include!(concat!(env!("OUT_DIR"), "/webroot.rs"));

fn content_type(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".js") {
        "text/javascript; charset=utf-8"
    } else if path.ends_with(".json") || path.ends_with(".webmanifest") {
        "application/json; charset=utf-8"
    } else if path.ends_with(".xml") {
        "application/xml; charset=utf-8"
    } else if path.ends_with(".txt") {
        "text/plain; charset=utf-8"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        "image/jpeg"
    } else if path.ends_with(".ico") {
        "image/x-icon"
    } else {
        "application/octet-stream"
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        206 => "Partial Content",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    }
}

struct Request {
    method: String,
    path: String,
}

/// Resolve a URL path to an embedded asset key. Mirrors the Next.js routes:
/// `/` -> index.html, extensionless generated routes, static public files.
fn resolve(raw_path: &str) -> Option<String> {
    let path = raw_path.split('?').next().unwrap_or("/");
    let path = url_decode(path);
    // Reject traversal / absolute tricks.
    if path.contains("..") || path.contains('\\') {
        return None;
    }
    let p = if path == "/" {
        "/index.html".to_string()
    } else if path.ends_with('/') {
        format!("{path}index.html")
    } else {
        path.to_string()
    };
    if asset_for(&p).is_some() {
        return Some(p);
    }
    // Next.js generated routes served extensionless by the original app.
    match p.as_str() {
        "/opengraph-image" => asset_for("/opengraph-image.png").map(|_| "/opengraph-image.png".into()),
        "/twitter-image" => asset_for("/opengraph-image.png").map(|_| "/opengraph-image.png".into()),
        "/manifest" => asset_for("/manifest.webmanifest").map(|_| "/manifest.webmanifest".into()),
        "/robots.txt" => asset_for("/robots.txt").map(|_| "/robots.txt".into()),
        "/sitemap.xml" => asset_for("/sitemap.xml").map(|_| "/sitemap.xml".into()),
        _ => None,
    }
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    loop {
        if buf.windows(4).any(|w| w == b"\r\n\r\n") || buf.len() > 64 * 1024 {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(_) => return None,
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let first = text.lines().next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();
    // Range / conditional headers are ignored by design (static assets,
    // always revalidated by browsers via our no-cache policy below is avoided:
    // we do send Last-Modified-less 200s; keep-alive is HTTP/1.0-simple).
    let _ = text;
    Some(Request { method, path })
}

fn respond(stream: &mut TcpStream, req: &Request) {
    let head_only = req.method == "HEAD";
    if req.method != "GET" && req.method != "HEAD" {
        let body = b"Method Not Allowed\n";
        let _ = write!(
            stream,
            "HTTP/1.1 405 {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reason(405),
            body.len()
        );
        if !head_only {
            let _ = stream.write_all(body);
        }
        return;
    }
    let Some(key) = resolve(&req.path) else {
        let body = b"404 Not Found\n";
        let _ = write!(
            stream,
            "HTTP/1.1 404 {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            reason(404),
            body.len()
        );
        if !head_only {
            let _ = stream.write_all(body);
        }
        return;
    };
    let Some(bytes) = asset_for(&key) else {
        return;
    };
    let host_note = "";
    let _ = host_note;
    let header = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: public, max-age=3600\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: strict-origin-when-cross-origin\r\nConnection: close\r\n\r\n",
        content_type(&key),
        bytes.len()
    );
    let _ = stream.write_all(header.as_bytes());
    if !head_only {
        let _ = stream.write_all(bytes);
    }
}

/// Serve forever on `addr` (e.g. "127.0.0.1:3000"). One thread per connection.
pub fn serve(addr: &str) -> std::io::Result<()> {
    let listener = TcpListener::bind(addr)?;
    eprintln!("data-monitor-web listening on http://{addr}/");
    for stream in listener.incoming() {
        match stream {
            Ok(mut s) => {
                std::thread::spawn(move || {
                    if let Some(req) = read_request(&mut s) {
                        respond(&mut s, &req);
                    }
                });
            }
            Err(e) => eprintln!("accept error: {e}"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_routes() {
        assert_eq!(resolve("/").as_deref(), Some("/index.html"));
        assert_eq!(resolve("/screenshots/dashboard-dark.png").as_deref(), Some("/screenshots/dashboard-dark.png"));
        assert_eq!(resolve("/robots.txt").as_deref(), Some("/robots.txt"));
        assert_eq!(resolve("/opengraph-image").as_deref(), Some("/opengraph-image.png"));
        assert_eq!(resolve("/missing.png"), None);
        assert_eq!(resolve("/../Cargo.toml"), None);
        assert_eq!(resolve("/%2e%2e/secret"), None);
    }

    #[test]
    fn decodes_and_types() {
        assert_eq!(url_decode("/screenshots/a%20b.png"), "/screenshots/a b.png");
        assert_eq!(content_type("/x.css"), "text/css; charset=utf-8");
        assert_eq!(content_type("/x.webmanifest"), "application/json; charset=utf-8");
    }
}
