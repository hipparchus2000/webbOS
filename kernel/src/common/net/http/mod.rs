//! HTTP/HTTPS Client
//!
//! HTTP/1.1 and HTTP/2 client implementation for WebbOS.
//!
//! Stage 73: `Content-Encoding: gzip` / `deflate` response
//! bodies are decoded transparently in `Response::parse`
//! (reusing the browser image module's inflate), and requests
//! advertise `Accept-Encoding: gzip, deflate, br`. Stage 74
//! added the Brotli decoder (`brotli.rs`, full RFC 7932
//! including the static dictionary). Plain
//! (identity) responses are untouched; a corrupt compressed
//! body is `HttpError::DecompressionFailed`, except on a
//! redirect response, whose body is discarded so the redirect
//! (and its cookies) still work.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::collections::BTreeMap;
use lazy_static::lazy_static;

use crate::net::{Ipv4Address, Port, socket};
use crate::net::socket::{SocketDomain, SocketType, SocketProtocol};
use crate::tls::TlsStream;
use crate::println;

pub mod brotli;
mod brotli_dict;
pub mod cookies;
pub mod websocket;

/// HTTP methods
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
    Head,
    Options,
    Patch,
    /// WebDAV/CalDAV (Bundle 1 sync).
    Report,
    Propfind,
}

impl Method {
    pub fn as_str(&self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
            Method::Patch => "PATCH",
            Method::Report => "REPORT",
            Method::Propfind => "PROPFIND",
        }
    }
}

/// HTTP version
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Version {
    Http10,
    Http11,
    Http2,
}

impl Version {
    pub fn as_str(&self) -> &'static str {
        match self {
            Version::Http10 => "HTTP/1.0",
            Version::Http11 => "HTTP/1.1",
            Version::Http2 => "HTTP/2",
        }
    }
}

/// HTTP request
#[derive(Debug, Clone)]
pub struct Request {
    pub method: Method,
    pub url: Url,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    pub version: Version,
    /// Stage 74 (SameSite): URL of the page that initiated
    /// this request, or None for a typed / history top-level
    /// navigation. Subresource, fetch/XHR, <img> and <script>
    /// callers must set this (and clear `top_level`) or their
    /// requests look first-party and Strict/Lax cookies leak
    /// cross-site.
    pub initiator: Option<String>,
    /// Stage 74: top-level navigation (vs subresource/fetch).
    pub top_level: bool,
    /// Stage 76: revocation (CRL/OCSP) fetches must neither send
    /// nor store cookies — they are not browsing, and a responder
    /// has no business tracking the client.
    pub no_cookies: bool,
    /// App principal for the network broker (permissions).
    /// None = native system service (sync, revocation, OTA),
    /// which is not an HTML app and keeps its own policy.
    pub principal: Option<crate::platform::permissions::Principal>,
    /// True only for a user-initiated top-level navigation.
    pub user_navigation: bool,
}

impl Request {
    /// Create new GET request
    pub fn get(url: &str) -> Result<Self, HttpError> {
        Ok(Self {
            method: Method::Get,
            url: Url::parse(url)?,
            headers: BTreeMap::new(),
            body: Vec::new(),
            version: Version::Http11,
            initiator: None,
            top_level: true,
            no_cookies: false,
            principal: None,
            user_navigation: false,
        })
    }

    /// Create new POST request
    pub fn post(url: &str, body: Vec<u8>) -> Result<Self, HttpError> {
        let mut req = Self {
            method: Method::Post,
            url: Url::parse(url)?,
            headers: BTreeMap::new(),
            body,
            version: Version::Http11,
            initiator: None,
            top_level: true,
            no_cookies: false,
            principal: None,
            user_navigation: false,
        };
        req.header("Content-Type", "application/x-www-form-urlencoded");
        Ok(req)
    }

    /// Add header
    pub fn header(&mut self, name: &str, value: &str) -> &mut Self {
        self.headers.insert(name.to_string(), value.to_string());
        self
    }

    /// Build request line and headers
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut result = Vec::new();
        
        // Request line
        result.extend_from_slice(self.method.as_str().as_bytes());
        result.push(b' ');
        result.extend_from_slice(self.url.path.as_bytes());
        if !self.url.query.is_empty() {
            result.push(b'?');
            result.extend_from_slice(self.url.query.as_bytes());
        }
        result.push(b' ');
        result.extend_from_slice(self.version.as_str().as_bytes());
        result.extend_from_slice(b"\r\n");
        
        // Host header (required for HTTP/1.1)
        result.extend_from_slice(b"Host: ");
        result.extend_from_slice(self.url.host.as_bytes());
        if self.url.port != 80 && self.url.port != 443 {
            result.push(b':');
            result.extend_from_slice(self.url.port.to_string().as_bytes());
        }
        result.extend_from_slice(b"\r\n");
        
        // Connection header
        result.extend_from_slice(b"Connection: close\r\n");
        
        // User-Agent
        result.extend_from_slice(b"User-Agent: WebbOS/1.0\r\n");
        
        // Accept
        result.extend_from_slice(b"Accept: text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8\r\n");
        result.extend_from_slice(b"Accept-Language: en-US,en;q=0.5\r\n");
        // Stage 73/74: gzip/deflate/br bodies are decoded in
        // Response::parse. A caller-supplied Accept-Encoding
        // header (below) replaces this default rather than
        // duplicating it.
        if !self
            .headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("accept-encoding"))
        {
            result.extend_from_slice(b"Accept-Encoding: gzip, deflate, br\r\n");
        }
        
        // Content-Length if body exists
        if !self.body.is_empty() {
            result.extend_from_slice(b"Content-Length: ");
            result.extend_from_slice(self.body.len().to_string().as_bytes());
            result.extend_from_slice(b"\r\n");
        }
        
        // Custom headers
        for (name, value) in &self.headers {
            result.extend_from_slice(name.as_bytes());
            result.extend_from_slice(b": ");
            result.extend_from_slice(value.as_bytes());
            result.extend_from_slice(b"\r\n");
        }
        
        // Empty line to end headers
        result.extend_from_slice(b"\r\n");
        
        // Body
        result.extend_from_slice(&self.body);
        
        result
    }
}

/// HTTP response
#[derive(Debug, Clone)]
pub struct Response {
    pub version: Version,
    pub status: u16,
    pub status_text: String,
    pub headers: BTreeMap<String, String>,
    /// Stage 72: every Set-Cookie header, in order. The headers
    /// map above collapses duplicates (last wins), which would
    /// lose all but one cookie per response.
    pub set_cookies: Vec<String>,
    pub body: Vec<u8>,
}

impl Response {
    /// Parse response from bytes
    pub fn parse(data: &[u8]) -> Result<(Self, usize), HttpError> {
        // Find end of headers
        let header_end = data.windows(4)
            .position(|w| w == b"\r\n\r\n")
            .ok_or(HttpError::InvalidResponse)?;
        
        let header_data = &data[..header_end];
        let body_start = header_end + 4;
        
        // Parse status line
        let status_line_end = header_data.iter()
            .position(|&b| b == b'\n')
            .ok_or(HttpError::InvalidResponse)?;
        let status_line = core::str::from_utf8(&header_data[..status_line_end])
            .map_err(|_| HttpError::InvalidResponse)?;
        
        let parts: Vec<&str> = status_line.split_whitespace().collect();
        if parts.len() < 3 {
            return Err(HttpError::InvalidResponse);
        }
        
        let version = match parts[0] {
            "HTTP/1.0" => Version::Http10,
            "HTTP/1.1" => Version::Http11,
            "HTTP/2" => Version::Http2,
            _ => return Err(HttpError::InvalidResponse),
        };
        
        let status: u16 = parts[1].parse().map_err(|_| HttpError::InvalidResponse)?;
        let status_text = parts[2..].join(" ");
        
        // Parse headers
        let mut headers: BTreeMap<String, String> = BTreeMap::new();
        let mut set_cookies: Vec<String> = Vec::new();
        let header_lines = core::str::from_utf8(&header_data[status_line_end + 1..])
            .map_err(|_| HttpError::InvalidResponse)?;
        
        for line in header_lines.lines() {
            if let Some(pos) = line.find(':') {
                let name = line[..pos].trim().to_lowercase();
                let value = line[pos + 1..].trim().to_string();
                if name == "set-cookie" {
                    set_cookies.push(value.clone());
                }
                if name == "content-encoding" {
                    // Repeated Content-Encoding headers are
                    // equivalent to one comma-joined header
                    // (RFC 9110 §8.4); combining preserves the
                    // full coding list for the decoder below.
                    if let Some(existing) = headers.get_mut(&name) {
                        existing.push_str(", ");
                        existing.push_str(&value);
                        continue;
                    }
                }
                headers.insert(name, value);
            }
        }
        
        // Wire body: chunked transfer coding wins over
        // Content-Length when both are present (RFC 9112
        // §6.3); otherwise Content-Length, else read to close.
        let chunked = headers
            .get("transfer-encoding")
            .map(|v| {
                v.split(',')
                    .any(|t| t.trim().eq_ignore_ascii_case("chunked"))
            })
            .unwrap_or(false);
        let wire_body = if chunked {
            Self::decode_chunked(&data[body_start..])?
        } else if let Some(len_str) = headers.get("content-length") {
            let content_len: usize = len_str.parse().map_err(|_| HttpError::InvalidResponse)?;
            if data.len() >= body_start + content_len {
                data[body_start..body_start + content_len].to_vec()
            } else {
                // Incomplete body
                Vec::new()
            }
        } else {
            // Read rest of data
            data[body_start..].to_vec()
        };
        let body_len = wire_body.len();

        // Stage 73: decode Content-Encoding (gzip/deflate)
        // transparently. Headers are left as received (fetch
        // exposes them); only the body changes. A redirect's
        // body is never rendered, so an undecodable one is
        // discarded rather than failing the redirect — its
        // Set-Cookie headers are still stored by the caller.
        let body = match decode_content_encoding(&headers, wire_body) {
            Ok(decoded) => decoded,
            Err(e) if is_redirect(status) => {
                println!(
                    "[http] discarding undecodable {} redirect body ({:?})",
                    status, e
                );
                Vec::new()
            }
            Err(e) => return Err(e),
        };
        
        Ok((Self {
            version,
            status,
            status_text,
            headers,
            set_cookies,
            body,
        }, body_start + body_len))
    }
    
    /// Decode chunked transfer encoding
    fn decode_chunked(data: &[u8]) -> Result<Vec<u8>, HttpError> {
        let mut result = Vec::new();
        let mut pos = 0;
        
        loop {
            if pos >= data.len() {
                break;
            }
            // Find end of chunk size line
            let line_end = data[pos..].iter()
                .position(|&b| b == b'\n')
                .ok_or(HttpError::InvalidResponse)?;
            
            // Parse chunk size (hex; ignore chunk extensions)
            let size_line = core::str::from_utf8(&data[pos..pos + line_end])
                .map_err(|_| HttpError::InvalidResponse)?
                .trim();
            let size_str = size_line.split(';').next().unwrap_or("").trim();
            let chunk_size = usize::from_str_radix(size_str, 16)
                .map_err(|_| HttpError::InvalidResponse)?;
            
            if chunk_size == 0 {
                break;
            }
            
            pos += line_end + 1;
            
            // Copy chunk data
            if pos + chunk_size > data.len() {
                return Err(HttpError::InvalidResponse);
            }
            result.extend_from_slice(&data[pos..pos + chunk_size]);
            pos += chunk_size;
            // Skip the trailing CRLF; a stream that ends right
            // after the chunk data (close-delimited) is
            // tolerated instead of slicing past the end.
            if pos + 2 <= data.len() && &data[pos..pos + 2] == b"\r\n" {
                pos += 2;
            } else if pos >= data.len() {
                break;
            } else {
                return Err(HttpError::InvalidResponse);
            }
        }
        
        Ok(result)
    }
}

/// URL parser
#[derive(Debug, Clone)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub path: String,
    pub query: String,
}

impl Url {
    /// Parse URL string
    pub fn parse(url: &str) -> Result<Self, HttpError> {
        // Find scheme
        let scheme_end = url.find("://")
            .ok_or(HttpError::InvalidUrl)?;
        let scheme = url[..scheme_end].to_string();
        
        let rest = &url[scheme_end + 3..];
        
        // Find path
        let (host_port, path_query) = if let Some(pos) = rest.find('/') {
            (&rest[..pos], &rest[pos..])
        } else {
            (rest, "/")
        };
        
        // Parse host and port
        let (host, port) = if let Some(pos) = host_port.find(':') {
            let host = host_port[..pos].to_string();
            let port: u16 = host_port[pos + 1..].parse()
                .map_err(|_| HttpError::InvalidUrl)?;
            (host, port)
        } else {
            let host = host_port.to_string();
            let port = match scheme.as_str() {
                "http" => 80,
                "https" => 443,
                _ => return Err(HttpError::InvalidUrl),
            };
            (host, port)
        };
        
        // Parse path and query
        let (path, query) = if let Some(pos) = path_query.find('?') {
            (path_query[..pos].to_string(), path_query[pos + 1..].to_string())
        } else {
            (path_query.to_string(), String::new())
        };
        
        Ok(Self {
            scheme,
            host,
            port,
            path,
            query,
        })
    }
    
    /// Check if HTTPS
    pub fn is_https(&self) -> bool {
        self.scheme == "https"
    }

    /// Resolve a `Location` header value against this URL (RFC 3986
    /// §5.2, relative resolution). TK-08: the client used to feed the
    /// raw Location straight back into `Url::parse`, so any relative
    /// redirect (`Location: /test.html`) failed with `InvalidUrl`
    /// even though the client claims to follow redirects.
    /// Handles: absolute URLs, scheme-relative (`//host/path`),
    /// absolute paths (`/test.html`), relative paths
    /// (`other.html`, `sub/page.html`, `../up.html`), and
    /// query-only (`?x=1`). A fragment (`#...`) is stripped: it is
    /// never sent to the server.
    pub fn resolve(&self, location: &str) -> Result<Self, HttpError> {
        let location = location.trim();
        let location = location.split('#').next().unwrap_or("");
        if location.is_empty() {
            return Err(HttpError::InvalidUrl);
        }
        // Absolute URL.
        if location.contains("://") {
            return Self::parse(location);
        }
        // Scheme-relative: //host/path keeps this URL's scheme.
        if let Some(rest) = location.strip_prefix("//") {
            return Self::parse(&alloc::format!("{}://{}", self.scheme, rest));
        }
        let mut out = self.clone();
        if let Some(rest) = location.strip_prefix('/') {
            // Absolute path: same scheme/host/port, new path+query.
            // Normalise here too: a Location like /sub/../test.html
            // must resolve to /test.html, not be sent verbatim.
            let (path, query) = split_path_query(&alloc::format!("/{}", rest));
            out.path = normalize_dot_segments(&path);
            out.query = query;
            return Ok(out);
        }
        if let Some(query) = location.strip_prefix('?') {
            // Query-only: same path, new query.
            out.query = query.to_string();
            return Ok(out);
        }
        // Relative path: merge with this URL's directory, then
        // normalise "." / ".." segments (RFC 3986 §5.2.4).
        let base_dir = match self.path.rfind('/') {
            Some(i) => &self.path[..i + 1],
            None => "/",
        };
        let merged = alloc::format!("{}{}", base_dir, location);
        let (path, query) = split_path_query(&merged);
        out.path = normalize_dot_segments(&path);
        out.query = query;
        Ok(out)
    }
}

impl core::fmt::Display for Url {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}://{}", self.scheme, self.host)?;
        let default_port = if self.scheme == "https" { 443 } else { 80 };
        if self.port != default_port {
            write!(f, ":{}", self.port)?;
        }
        write!(f, "{}", self.path)?;
        if !self.query.is_empty() {
            write!(f, "?{}", self.query)?;
        }
        Ok(())
    }
}

/// Split "path?query" into (path, query); no '?' means an empty query.
fn split_path_query(pq: &str) -> (String, String) {
    match pq.find('?') {
        Some(i) => (pq[..i].to_string(), pq[i + 1..].to_string()),
        None => (pq.to_string(), String::new()),
    }
}

/// RFC 3986 §5.2.4 remove_dot_segments, for absolute paths.
fn normalize_dot_segments(path: &str) -> String {
    let mut out: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                out.pop();
            }
            s => out.push(s),
        }
    }
    let mut result = String::from("/");
    result.push_str(&out.join("/"));
    // A trailing "/.", "/.." or "/" means the resolved path is a
    // directory, so it keeps its trailing slash.
    if (path.ends_with('/') || path.ends_with("/.") || path.ends_with("/.."))
        && !result.ends_with('/')
    {
        result.push('/');
    }
    result
}

/// HTTP client
pub struct Client {
    timeout_ms: u64,
    follow_redirects: bool,
    max_redirects: u32,
}

impl Client {
    /// Create new HTTP client
    pub fn new() -> Self {
        Self {
            timeout_ms: 30000,
            follow_redirects: true,
            max_redirects: 10,
        }
    }
    
    /// Send HTTP request
    pub fn request(&self, req: &Request) -> Result<Response, HttpError> {
        self.request_depth(req, 0)
    }

    /// Send HTTP request, counting redirect/fallback hops. Without the
    /// depth bound, `http://example.com` (301 to https) + the HTTPS
    /// fallback to plain HTTP in `request_https` recursed forever and
    /// would overflow the stack.
    fn request_depth(&self, req: &Request, depth: u32) -> Result<Response, HttpError> {
        if depth > self.max_redirects {
            return Err(HttpError::TooManyRedirects);
        }
        // Stage 72 (cookies): the jar owns the Cookie header.
        // Strip any Cookie header carried over from the previous
        // redirect hop (or set by JS fetch, where it is a
        // forbidden header) and recompute it for this hop's URL,
        // so cookies set on a 302 are sent on the follow-up and
        // never leak to a different host/path/scheme.
        // Network broker: every hop, including redirects, is
        // re-checked against the app principal.
        if let Some(principal) = &req.principal {
            let url = alloc::format!("{}", req.url);
            if let Err(e) = crate::platform::permissions::check_network(
                principal,
                &url,
                req.user_navigation,
            ) {
                println!("[http] blocked by app permissions: {}", e);
                return Err(HttpError::ConnectionFailed);
            }
            if crate::platform::permissions::record_network(principal, &req.url.host, 0).is_err() {
                println!("[http] network rate/quota exceeded for {}", principal.app_id);
                return Err(HttpError::ConnectionFailed);
            }
        }
        let mut effective = req.clone();
        effective
            .headers
            .retain(|k, _| !k.eq_ignore_ascii_case("cookie"));
        let partition = effective
            .principal
            .as_ref()
            .map(|p| p.storage_partition())
            .unwrap_or_else(|| String::from("browser"));
        let ctx = cookies::RequestContext {
            initiator: effective.initiator.as_deref(),
            top_level: effective.top_level,
            method_safe: matches!(effective.method, Method::Get | Method::Head),
            partition: &partition,
        };
        if !effective.no_cookies {
            if let Some(cookie) = cookies::header_for(&effective.url, &ctx) {
                effective.headers.insert(String::from("Cookie"), cookie);
            }
        }
        if effective.url.is_https() {
            self.request_https(&effective, depth)
        } else {
            self.request_http(&effective, depth)
        }
    }

    /// Send HTTP request (plaintext)
    fn request_http(&self, req: &Request, depth: u32) -> Result<Response, HttpError> {
        // Resolve host
        let ip = resolve_host(&req.url.host)?;
        if let Some(principal) = &req.principal {
            if crate::platform::permissions::check_resolved_ip(
                principal,
                &req.url.host,
                *ip.as_bytes(),
                req.user_navigation,
            )
            .is_err()
            {
                println!("[http] {} resolved to a private address — blocked", req.url.host);
                return Err(HttpError::ConnectionFailed);
            }
        }
        
        // Create socket
        let fd = socket::socket(SocketDomain::Inet, SocketType::Stream, SocketProtocol::Tcp)
            .map_err(|_| HttpError::ConnectionFailed)?;
        
        // Connect
        let _addr = crate::net::SocketAddr::new_v4(ip, Port::new(req.url.port));
        socket::connect(fd, ip, Port::new(req.url.port))
            .map_err(|_| HttpError::ConnectionFailed)?;
        
        // Send request
        let request_data = req.to_bytes();
        socket::send(fd, &request_data, 0)
            .map_err(|_| HttpError::ConnectionFailed)?;

        // Receive response
        let mut response_data = Vec::new();
        let mut buffer = [0u8; 4096];

        loop {
            match socket::recv(fd, &mut buffer, 0) {
                Ok(n) if n > 0 => response_data.extend_from_slice(&buffer[..n]),
                _ => break,
            }
        }
        
        // Close socket
        let _ = socket::close(fd);

        // Parse response
        let (response, _) = Response::parse(&response_data)?;
        // Stage 72: store cookies even on redirect responses,
        // before following the redirect.
        if let Some(principal) = &req.principal {
            crate::platform::permissions::record_network_bytes(principal, response.body.len() as u64);
        }
        if !req.no_cookies {
            let partition = req
                .principal
                .as_ref()
                .map(|p| p.storage_partition())
                .unwrap_or_else(|| String::from("browser"));
            cookies::store_from_response(&req.url, &response.set_cookies, &partition);
        }

        // Handle redirects: resolve the Location against the
        // request URL (TK-08) — a relative Location is not a URL.
        if self.follow_redirects && is_redirect(response.status) {
            if let Some(location) = response.headers.get("location") {
                let url = req.url.resolve(location)?;
                // 303: switch to GET and drop the body (per RFC 9110);
                // other redirects keep the method and body.
                let (method, body) = if response.status == 303
                    && req.method != Method::Get
                    && req.method != Method::Head
                {
                    (Method::Get, Vec::new())
                } else {
                    (req.method, req.body.clone())
                };
                let headers = redirect_headers(req, &url);
                let new_req = Request {
                    method,
                    initiator: redirect_initiator(req, &url),
                    top_level: req.top_level,
                    no_cookies: req.no_cookies,
                    principal: req.principal.clone(),
                    user_navigation: req.user_navigation,
                    url,
                    headers,
                    body,
                    version: req.version,
                };
                return self.request_depth(&new_req, depth + 1);
            }
        }

        Ok(response)
    }

    /// Send HTTPS request (TLS 1.3, no fallback).
    ///
    /// Stage 62: this used to send a bare ClientHello, give up, and
    /// silently retry the same request over PLAIN HTTP — exactly the
    /// downgrade Jeff forbade. Now the TLS handshake runs for real
    /// (see `crate::tls::TlsStream`); any handshake, certificate or
    /// transport failure returns `HttpError::TlsError` and the
    /// request is never sent in the clear.
    fn request_https(&self, req: &Request, depth: u32) -> Result<Response, HttpError> {
        let _ = depth;
        // Resolve host
        let ip = resolve_host(&req.url.host)?;

        // TLS handshake (SNI + hostname = the URL host). Fails loudly.
        let mut stream = TlsStream::connect(&req.url.host, ip, req.url.port)
            .map_err(|e| {
                println!("[http] TLS handshake failed: {:?}", e);
                HttpError::TlsError
            })?;

        // Send request inside the encrypted records.
        let request_data = req.to_bytes();
        stream
            .write_all(&request_data)
            .map_err(|_| HttpError::TlsError)?;

        // Receive response until the server closes (close_notify or
        // TCP close), exactly like the plaintext path.
        let mut response_data = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(n) if n > 0 => response_data.extend_from_slice(&buffer[..n]),
                Ok(_) => break,
                Err(_) => break,
            }
        }
        stream.close();

        // Parse response (redirects are handled by the caller loop in
        // request_depth — a redirect to an https: URL re-enters here,
        // a redirect to http: is server-directed, not a fallback).
        let (response, _) = Response::parse(&response_data)?;
        if let Some(principal) = &req.principal {
            crate::platform::permissions::record_network_bytes(principal, response.body.len() as u64);
        }
        if !req.no_cookies {
            let partition = req
                .principal
                .as_ref()
                .map(|p| p.storage_partition())
                .unwrap_or_else(|| String::from("browser"));
            cookies::store_from_response(&req.url, &response.set_cookies, &partition);
        }

        if self.follow_redirects && is_redirect(response.status) {
            if let Some(location) = response.headers.get("location") {
                let url = req.url.resolve(location)?;
                let (method, body) = if response.status == 303
                    && req.method != Method::Get
                    && req.method != Method::Head
                {
                    (Method::Get, Vec::new())
                } else {
                    (req.method, req.body.clone())
                };
                let headers = redirect_headers(req, &url);
                let new_req = Request {
                    method,
                    initiator: redirect_initiator(req, &url),
                    top_level: req.top_level,
                    no_cookies: req.no_cookies,
                    principal: req.principal.clone(),
                    user_navigation: req.user_navigation,
                    url,
                    headers,
                    body,
                    version: req.version,
                };
                return self.request_depth(&new_req, depth + 1);
            }
        }

        Ok(response)
    }

    /// Send GET request
    pub fn get(&self, url: &str) -> Result<Response, HttpError> {
        let req = Request::get(url)?;
        self.request(&req)
    }
    
    /// Send POST request
    pub fn post(&self, url: &str, body: Vec<u8>) -> Result<Response, HttpError> {
        let req = Request::post(url, body)?;
        self.request(&req)
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

/// HTTP error types
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpError {
    Success = 0,
    InvalidUrl = 1,
    InvalidResponse = 2,
    ConnectionFailed = 3,
    Timeout = 4,
    TooManyRedirects = 5,
    TlsError = 6,
    /// Stage 73: Content-Encoding body could not be decoded
    /// (corrupt gzip/deflate, unsupported coding, or decoded
    /// size over the cap).
    DecompressionFailed = 7,
    Unknown = 255,
}

/// Cap on a decoded response body (Stage 73): bounds a
/// decompression bomb well inside the guest heap. Plain
/// bodies keep their existing (uncapped, read-to-close)
/// behaviour.
const MAX_DECODED_BODY: usize = 16 * 1024 * 1024;

/// Decode a response body per its Content-Encoding header
/// (Stage 73, Brotli Stage 74). Codings are listed in the
/// order they were applied, so they are removed in reverse.
/// `identity` (and no header) returns the body untouched;
/// `gzip`/`x-gzip` and `deflate` use the image module's
/// inflate; `br` uses the Brotli decoder; anything else is
/// an error rather than garbage handed to the parser. Empty
/// bodies (HEAD, 204, redirects) are never decoded.
fn decode_content_encoding(
    headers: &BTreeMap<String, String>,
    body: Vec<u8>,
) -> Result<Vec<u8>, HttpError> {
    if body.is_empty() {
        return Ok(body);
    }
    let Some(encoding) = headers.get("content-encoding") else {
        return Ok(body);
    };
    let mut decoded = body;
    for coding in encoding.rsplit(',') {
        let coding = coding.trim();
        if coding.is_empty() || coding.eq_ignore_ascii_case("identity") {
            continue;
        }
        let result = if coding.eq_ignore_ascii_case("gzip")
            || coding.eq_ignore_ascii_case("x-gzip")
        {
            crate::browser::image::gunzip(&decoded, MAX_DECODED_BODY)
        } else if coding.eq_ignore_ascii_case("deflate") {
            crate::browser::image::http_deflate(&decoded, MAX_DECODED_BODY)
        } else if coding.eq_ignore_ascii_case("br") {
            brotli::brotli_decompress(&decoded, MAX_DECODED_BODY)
        } else {
            println!("[http] unsupported Content-Encoding: {}", coding);
            return Err(HttpError::DecompressionFailed);
        };
        decoded = result.map_err(|e| {
            println!("[http] {} body decode failed: {}", coding, e);
            HttpError::DecompressionFailed
        })?;
    }
    Ok(decoded)
}

/// Resolve hostname to IP
fn resolve_host(host: &str) -> Result<Ipv4Address, HttpError> {
    // Check if it's already an IP address
    if let Some(ip) = parse_ipv4(host) {
        return Ok(ip);
    }

    // Try DNS lookup
    use crate::net::dns;
    if let Some(ip) = dns::resolve(host) {
        Ok(ip)
    } else {
        Err(HttpError::ConnectionFailed)
    }
}

/// Parse IPv4 address
fn parse_ipv4(s: &str) -> Option<Ipv4Address> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    
    let mut bytes = [0u8; 4];
    for (i, part) in parts.iter().enumerate() {
        bytes[i] = part.parse().ok()?;
    }
    
    Some(Ipv4Address::new(bytes))
}

/// Check if status code is redirect
/// Stage 74 (SameSite): the initiator for a redirect hop.
/// A hop to a different site (schemeful registrable domain)
/// makes the rest of the chain cross-site: the previous
/// hop's URL becomes the initiator, so the target's Strict
/// cookies are withheld and its Lax cookies only go on a
/// top-level safe-method navigation. This is what stops a
/// typed navigation A -> 302 -> B from carrying B's Strict
/// cookies, and a fetch A -> B -> A from regaining A's.
/// A same-site hop keeps the original initiator untouched.
fn redirect_initiator(req: &Request, next: &Url) -> Option<String> {
    let same_site = req.url.scheme.eq_ignore_ascii_case(&next.scheme)
        && cookies::registrable_domain(&req.url.host)
            == cookies::registrable_domain(&next.host);
    if same_site {
        req.initiator.clone()
    } else {
        Some(alloc::format!("{}", req.url))
    }
}


/// Headers for a redirect hop: Authorization is stripped
/// when the hop crosses to a different host (Bundle 1:
/// CalDAV Basic credentials must never follow a redirect
/// off-server; same rule browsers apply to fetch).
fn redirect_headers(req: &Request, next: &Url) -> BTreeMap<String, String> {
    let mut headers = req.headers.clone();
    if !req.url.host.eq_ignore_ascii_case(&next.host) {
        headers.retain(|k, _| !k.eq_ignore_ascii_case("authorization"));
    }
    headers
}

fn is_redirect(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

// Global HTTP client
lazy_static! {
    static ref HTTP_CLIENT: Client = Client::new();
}

/// Simple GET request
pub fn get(url: &str) -> Result<Response, HttpError> {
    HTTP_CLIENT.get(url)
}

/// Simple POST request
pub fn post(url: &str, body: Vec<u8>) -> Result<Response, HttpError> {
    HTTP_CLIENT.post(url, body)
}

/// Send an arbitrary request (method / headers / body) — used by
/// JS fetch() / XMLHttpRequest (Stage 61, V8 compatability).
pub fn request(req: &Request) -> Result<Response, HttpError> {
    HTTP_CLIENT.request(req)
}

/// Initialize HTTP client
pub fn init() {
    println!("[http] HTTP/HTTPS client initialized");
    println!("[http] Supported: HTTP/1.1, HTTPS via TLS 1.3 (ChaCha20-Poly1305, X25519)");
}

/// Print HTTP response
pub fn print_response(response: &Response) {
    println!("HTTP Response:");
    println!("  Status: {} {}", response.status, response.status_text);
    println!("  Version: {:?}", response.version);
    println!("  Headers:");
    for (name, value) in &response.headers {
        println!("    {}: {}", name, value);
    }
    println!("  Body length: {} bytes", response.body.len());
    
    // Try to print body as text
    if let Ok(text) = core::str::from_utf8(&response.body[..response.body.len().min(200)]) {
        println!("  Body preview: {}", text);
    }
}
