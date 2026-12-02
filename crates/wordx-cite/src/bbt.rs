use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use serde_json::{Map, Value, json};

use crate::CiteError;
use crate::backend::BibEntry;
use crate::bib_file::{csl_object_to_bib_entry, parse_csl_json, parse_csl_value};

pub const DEFAULT_BBT_ENDPOINT: &str = "127.0.0.1:23119";
pub const DEFAULT_BBT_RPC_PATH: &str = "/better-bibtex/json-rpc";
pub const DEFAULT_BBT_TIMEOUT_MS: u64 = 150;
pub const MAX_HTTP_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;

/// Minimal zero-dependency Better BibTeX JSON-RPC 2.0 client over `std::net::TcpStream`
/// with bounded connect/read/write timeouts (default `127.0.0.1:23119`, `150ms`).
#[derive(Debug, Clone)]
pub struct BbtClient {
    endpoint: String,
    timeout: Duration,
}

impl Default for BbtClient {
    fn default() -> Self {
        Self::default_local()
    }
}

impl BbtClient {
    pub fn default_local() -> Self {
        Self::new(
            DEFAULT_BBT_ENDPOINT,
            Duration::from_millis(DEFAULT_BBT_TIMEOUT_MS),
        )
    }

    pub fn new(endpoint: impl Into<String>, timeout: Duration) -> Self {
        Self {
            endpoint: endpoint.into(),
            timeout,
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Queries Better BibTeX `item.search` over local JSON-RPC 2.0.
    pub fn search_entries(&self, query: &str, limit: usize) -> Result<Vec<BibEntry>, CiteError> {
        let result = self.rpc_call("item.search", json!([query]))?;
        let arr = result.as_array().ok_or_else(|| {
            CiteError::BibParse("Better BibTeX item.search result was not an array".into())
        })?;
        let effective_limit = limit.max(1);
        let mut out = Vec::with_capacity(arr.len().min(effective_limit));
        let mut used_keys = HashSet::new();
        for raw_item in arr.iter().take(effective_limit) {
            let normalized = normalize_bbt_search_item(raw_item)?;
            out.push(csl_object_to_bib_entry(&normalized, &mut used_keys));
        }
        Ok(out)
    }

    /// Resolves `@citekey` / citekey items via Better BibTeX `item.export(..., "csljson")`.
    pub fn resolve_citekeys(&self, keys: &[&str]) -> Result<Vec<BibEntry>, CiteError> {
        let clean_keys: Vec<String> = keys
            .iter()
            .map(|k| k.trim().strip_prefix('@').unwrap_or(k.trim()).trim())
            .filter(|k| !k.is_empty())
            .map(str::to_string)
            .collect();
        if clean_keys.is_empty() {
            return Err(CiteError::EmptyEntries);
        }

        let result = self.rpc_call("item.export", json!([clean_keys, "csljson"]))?;
        let parsed = match result {
            Value::String(ref s) => parse_csl_json(s)?,
            Value::Array(ref arr) if arr.len() == 3 && arr[0].is_number() && arr[2].is_string() => {
                parse_csl_json(arr[2].as_str().unwrap_or("[]"))?
            }
            other => parse_csl_value(&other)?,
        };

        let mut ordered = Vec::with_capacity(clean_keys.len());
        for wanted in &clean_keys {
            let found = parsed
                .iter()
                .find(|e| {
                    e.key == *wanted
                        || e.csl_json
                            .get("citation-key")
                            .and_then(|v| v.as_str())
                            .is_some_and(|ck| ck == wanted)
                        || e.uri == *wanted
                })
                .cloned()
                .ok_or_else(|| CiteError::ItemKeyNotFound(wanted.clone()))?;
            ordered.push(found);
        }
        Ok(ordered)
    }

    /// Sends one HTTP/1.1 JSON-RPC 2.0 POST request within `self.timeout`.
    pub fn rpc_call(&self, method: &str, params: Value) -> Result<Value, CiteError> {
        let (host_port, path) = parse_endpoint(&self.endpoint)?;
        let addrs: Vec<_> = host_port
            .to_socket_addrs()
            .map_err(|e| CiteError::BibParse(format!("invalid BBT endpoint '{host_port}': {e}")))?
            .collect();
        if addrs.is_empty() {
            return Err(CiteError::BibParse(format!(
                "BBT endpoint '{host_port}' resolved to no addresses"
            )));
        }

        let mut last_err: Option<std::io::Error> = None;
        let mut connected: Option<TcpStream> = None;
        for addr in addrs {
            match TcpStream::connect_timeout(&addr, self.timeout) {
                Ok(s) => {
                    connected = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let mut stream = connected.ok_or_else(|| {
            last_err
                .map(CiteError::Io)
                .unwrap_or_else(|| CiteError::BibParse("failed to connect to BBT RPC".into()))
        })?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;

        let body = serde_json::to_string(&json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
            "id": 1
        }))?;
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(req.as_bytes())?;
        stream.flush()?;

        let raw_resp = read_http_response(&mut stream)?;
        let rpc_val: Value = serde_json::from_slice(&raw_resp)?;
        if let Some(err) = rpc_val.get("error").filter(|v| !v.is_null()) {
            return Err(CiteError::BibParse(format!(
                "Better BibTeX JSON-RPC error: {err}"
            )));
        }
        rpc_val
            .get("result")
            .cloned()
            .ok_or_else(|| CiteError::BibParse("Better BibTeX JSON-RPC missing 'result'".into()))
    }
}

fn parse_endpoint(raw: &str) -> Result<(String, String), CiteError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((
            DEFAULT_BBT_ENDPOINT.to_string(),
            DEFAULT_BBT_RPC_PATH.to_string(),
        ));
    }
    let after_scheme = if let Some(rest) = trimmed.strip_prefix("http://") {
        rest
    } else if trimmed.starts_with("https://") {
        return Err(CiteError::BibParse(
            "https:// is not supported for local Better BibTeX RPC (use http:// or host:port)"
                .into(),
        ));
    } else {
        trimmed
    };

    if let Some((host_port, rest_path)) = after_scheme.split_once('/') {
        let path = if rest_path.trim().is_empty() {
            DEFAULT_BBT_RPC_PATH.to_string()
        } else {
            format!("/{}", rest_path.trim_start_matches('/'))
        };
        Ok((host_port.trim().to_string(), path))
    } else {
        Ok((
            after_scheme.trim().to_string(),
            DEFAULT_BBT_RPC_PATH.to_string(),
        ))
    }
}

pub(crate) struct BoundedHttpResponse {
    pub status_code: u16,
    pub status_line: String,
    pub body: Vec<u8>,
}

pub(crate) fn find_header_end(buf: &[u8]) -> Option<(usize, usize)> {
    let crlf = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| (i, i + 4));
    let lf = buf
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|i| (i, i + 2));
    match (crlf, lf) {
        (Some(a), Some(b)) => Some(if a.0 <= b.0 { a } else { b }),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChunkPhase {
    SizeLine,
    Data { remaining: usize },
    DataCrlf { saw_cr: bool },
    Trailers,
    Done,
}

struct IncrementalChunkedDecoder {
    phase: ChunkPhase,
    pos: usize,
    out: Vec<u8>,
}

impl IncrementalChunkedDecoder {
    fn new(start_pos: usize) -> Self {
        Self {
            phase: ChunkPhase::SizeLine,
            pos: start_pos,
            out: Vec::new(),
        }
    }

    fn advance(
        &mut self,
        raw: &[u8],
        max_body_bytes: usize,
        context: &str,
        make_err: fn(String) -> CiteError,
    ) -> Result<bool, CiteError> {
        loop {
            match self.phase {
                ChunkPhase::SizeLine => {
                    let Some(rel_nl) = raw[self.pos..].iter().position(|&b| b == b'\n') else {
                        if raw.len().saturating_sub(self.pos) > MAX_HTTP_HEADER_BYTES {
                            return Err(make_err(format!(
                                "HTTP chunk header from {context} exceeds maximum allowed {MAX_HTTP_HEADER_BYTES} bytes"
                            )));
                        }
                        return Ok(false);
                    };
                    let line_end = self.pos + rel_nl;
                    let line_bytes = if line_end > self.pos && raw[line_end - 1] == b'\r' {
                        &raw[self.pos..line_end - 1]
                    } else {
                        &raw[self.pos..line_end]
                    };
                    if line_bytes.len() > MAX_HTTP_HEADER_BYTES {
                        return Err(make_err(format!(
                            "HTTP chunk header from {context} exceeds maximum allowed {MAX_HTTP_HEADER_BYTES} bytes"
                        )));
                    }
                    let line_str = std::str::from_utf8(line_bytes).map_err(|e| {
                        make_err(format!("non-UTF-8 chunk header from {context}: {e}"))
                    })?;
                    let hex_len = line_str.split(';').next().unwrap_or("").trim();
                    let chunk_len = usize::from_str_radix(hex_len, 16).map_err(|e| {
                        make_err(format!(
                            "invalid chunk size '{hex_len}' from {context}: {e}"
                        ))
                    })?;
                    self.pos = line_end + 1;

                    if chunk_len == 0 {
                        self.phase = ChunkPhase::Trailers;
                    } else {
                        if self
                            .out
                            .len()
                            .checked_add(chunk_len)
                            .is_none_or(|total| total > max_body_bytes)
                        {
                            return Err(make_err(format!(
                                "chunked HTTP response from {context} exceeds maximum allowed {max_body_bytes} bytes"
                            )));
                        }
                        self.phase = ChunkPhase::Data {
                            remaining: chunk_len,
                        };
                    }
                }
                ChunkPhase::Data { remaining } => {
                    let avail = raw.len().saturating_sub(self.pos);
                    if avail == 0 {
                        return Ok(false);
                    }
                    let take = avail.min(remaining);
                    self.out.extend_from_slice(&raw[self.pos..self.pos + take]);
                    self.pos += take;
                    let rem = remaining - take;
                    if rem == 0 {
                        self.phase = ChunkPhase::DataCrlf { saw_cr: false };
                    } else {
                        self.phase = ChunkPhase::Data { remaining: rem };
                        return Ok(false);
                    }
                }
                ChunkPhase::DataCrlf { saw_cr } => {
                    if self.pos >= raw.len() {
                        return Ok(false);
                    }
                    if !saw_cr {
                        if raw[self.pos] == b'\r' {
                            self.pos += 1;
                            self.phase = ChunkPhase::DataCrlf { saw_cr: true };
                        } else if raw[self.pos] == b'\n' {
                            self.pos += 1;
                            self.phase = ChunkPhase::SizeLine;
                        } else {
                            return Err(make_err(format!(
                                "malformed HTTP chunk terminator from {context}"
                            )));
                        }
                    } else if raw[self.pos] == b'\n' {
                        self.pos += 1;
                        self.phase = ChunkPhase::SizeLine;
                    } else {
                        return Err(make_err(format!(
                            "malformed HTTP chunk terminator from {context}"
                        )));
                    }
                }
                ChunkPhase::Trailers => {
                    let Some(rel_nl) = raw[self.pos..].iter().position(|&b| b == b'\n') else {
                        if raw.len().saturating_sub(self.pos) > MAX_HTTP_HEADER_BYTES {
                            return Err(make_err(format!(
                                "HTTP chunk trailers from {context} exceed maximum allowed {MAX_HTTP_HEADER_BYTES} bytes"
                            )));
                        }
                        return Ok(false);
                    };
                    let line_end = self.pos + rel_nl;
                    let trailer_line = if line_end > self.pos && raw[line_end - 1] == b'\r' {
                        &raw[self.pos..line_end - 1]
                    } else {
                        &raw[self.pos..line_end]
                    };
                    if trailer_line.len() > MAX_HTTP_HEADER_BYTES {
                        return Err(make_err(format!(
                            "HTTP chunk trailers from {context} exceed maximum allowed {MAX_HTTP_HEADER_BYTES} bytes"
                        )));
                    }
                    self.pos = line_end + 1;
                    if trailer_line.is_empty() {
                        self.phase = ChunkPhase::Done;
                        return Ok(true);
                    }
                }
                ChunkPhase::Done => return Ok(true),
            }
        }
    }

    fn finish_eof(
        self,
        context: &str,
        make_err: fn(String) -> CiteError,
    ) -> Result<Vec<u8>, CiteError> {
        match self.phase {
            ChunkPhase::Done | ChunkPhase::Trailers => Ok(self.out),
            ChunkPhase::SizeLine => Err(make_err(format!(
                "truncated chunked HTTP response from {context}"
            ))),
            ChunkPhase::Data { .. } => Err(make_err(format!(
                "incomplete HTTP chunk payload from {context}"
            ))),
            ChunkPhase::DataCrlf { .. } => Err(make_err(format!(
                "truncated chunk terminator from {context}"
            ))),
        }
    }
}

pub(crate) fn read_bounded_http_response(
    stream: &mut TcpStream,
    max_body_bytes: usize,
    context: &str,
    make_err: fn(String) -> CiteError,
) -> Result<BoundedHttpResponse, CiteError> {
    let mut raw = Vec::with_capacity(4096);
    let mut chunk = [0u8; 4096];
    let mut hdr_info: Option<(usize, usize)> = None;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut chunk_decoder: Option<IncrementalChunkedDecoder> = None;
    let mut total_body_wire = 0usize;
    let mut status_code: u16 = 0;
    let mut status_line = String::new();
    let max_wire_chunked = max_body_bytes.saturating_add(MAX_HTTP_HEADER_BYTES);

    loop {
        if let Some((_, body_start)) = hdr_info {
            if is_chunked {
                let dec =
                    chunk_decoder.get_or_insert_with(|| IncrementalChunkedDecoder::new(body_start));
                if dec.advance(&raw, max_body_bytes, context, make_err)? {
                    return Ok(BoundedHttpResponse {
                        status_code,
                        status_line,
                        body: std::mem::take(&mut dec.out),
                    });
                }
                if dec.pos > 0 {
                    let rem = raw.len() - dec.pos;
                    raw.copy_within(dec.pos.., 0);
                    raw.truncate(rem);
                    dec.pos = 0;
                }
            } else if let Some(len) = content_length {
                if raw.len().saturating_sub(body_start) >= len {
                    break;
                }
            }
        }

        let n = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(CiteError::Io(e)),
        };
        raw.extend_from_slice(&chunk[..n]);

        if hdr_info.is_none() {
            if let Some((hdr_end, body_start)) = find_header_end(&raw) {
                if hdr_end > MAX_HTTP_HEADER_BYTES {
                    return Err(make_err(format!(
                        "HTTP response headers from {context} exceed maximum allowed {MAX_HTTP_HEADER_BYTES} bytes"
                    )));
                }
                let hdr_str = std::str::from_utf8(&raw[..hdr_end]).map_err(|e| {
                    make_err(format!(
                        "non-UTF-8 HTTP response header from {context}: {e}"
                    ))
                })?;
                let mut lines = hdr_str.lines();
                let first_line = lines.next().unwrap_or("");
                status_line = first_line.to_string();
                status_code = first_line
                    .split_whitespace()
                    .nth(1)
                    .and_then(|s| s.parse::<u16>().ok())
                    .ok_or_else(|| {
                        make_err(format!(
                            "malformed HTTP status line from {context}: '{first_line}'"
                        ))
                    })?;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        let kl = k.trim();
                        let vl = v.trim();
                        if kl.eq_ignore_ascii_case("content-length") {
                            let parsed = vl.parse::<usize>().map_err(|e| {
                                make_err(format!(
                                    "invalid Content-Length '{vl}' from {context}: {e}"
                                ))
                            })?;
                            if parsed > max_body_bytes {
                                return Err(make_err(format!(
                                    "HTTP response Content-Length {parsed} bytes from {context} exceeds maximum allowed {max_body_bytes} bytes"
                                )));
                            }
                            content_length = Some(parsed);
                        } else if kl.eq_ignore_ascii_case("transfer-encoding")
                            && vl
                                .split(',')
                                .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"))
                        {
                            is_chunked = true;
                        }
                    }
                }
                total_body_wire = raw.len().saturating_sub(body_start);
                hdr_info = Some((hdr_end, body_start));
            } else if raw.len() > MAX_HTTP_HEADER_BYTES {
                return Err(make_err(format!(
                    "HTTP response headers from {context} exceed maximum allowed {MAX_HTTP_HEADER_BYTES} bytes"
                )));
            }
        } else {
            total_body_wire = total_body_wire.saturating_add(n);
        }

        if hdr_info.is_some() {
            if is_chunked {
                if total_body_wire > max_wire_chunked {
                    return Err(make_err(format!(
                        "chunked HTTP response from {context} exceeds maximum allowed {max_body_bytes} bytes"
                    )));
                }
            } else if content_length.is_none() && total_body_wire > max_body_bytes {
                return Err(make_err(format!(
                    "HTTP response body from {context} exceeds maximum allowed {max_body_bytes} bytes"
                )));
            }
        }
    }

    let (_, body_start) = hdr_info
        .ok_or_else(|| make_err(format!("empty or incomplete HTTP response from {context}")))?;
    let body = if is_chunked {
        let mut dec = chunk_decoder.unwrap_or_else(|| IncrementalChunkedDecoder::new(body_start));
        let _ = dec.advance(&raw, max_body_bytes, context, make_err)?;
        dec.finish_eof(context, make_err)?
    } else if let Some(len) = content_length {
        let end = body_start.saturating_add(len).min(raw.len());
        raw[body_start..end].to_vec()
    } else {
        raw[body_start..].to_vec()
    };

    Ok(BoundedHttpResponse {
        status_code,
        status_line,
        body,
    })
}

fn read_http_response(stream: &mut TcpStream) -> Result<Vec<u8>, CiteError> {
    let resp = read_bounded_http_response(
        stream,
        MAX_HTTP_RESPONSE_BYTES,
        "Better BibTeX RPC",
        CiteError::BibParse,
    )?;
    if resp.status_code != 200 {
        return Err(CiteError::BibParse(format!(
            "Better BibTeX HTTP error: {}",
            resp.status_line
        )));
    }
    Ok(resp.body)
}

fn normalize_bbt_search_item(raw: &Value) -> Result<Map<String, Value>, CiteError> {
    let obj = raw
        .as_object()
        .ok_or_else(|| CiteError::BibParse("BBT search entry must be a JSON object".into()))?;
    let mut out = obj.clone();

    if !out.contains_key("author") {
        if let Some(creators) = obj.get("creators").and_then(|v| v.as_array()) {
            let mut authors = Vec::new();
            for c in creators {
                let ctype = c
                    .get("creatorType")
                    .and_then(|v| v.as_str())
                    .unwrap_or("author");
                if ctype != "author" {
                    continue;
                }
                if let Some(name) = c
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    authors.push(json!({ "literal": name.trim() }));
                } else {
                    let fam = c
                        .get("lastName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    let giv = c
                        .get("firstName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if !fam.is_empty() && !giv.is_empty() {
                        authors.push(json!({ "family": fam, "given": giv }));
                    } else if !fam.is_empty() {
                        authors.push(json!({ "family": fam }));
                    }
                }
            }
            if !authors.is_empty() {
                out.insert("author".to_string(), Value::Array(authors));
            }
        }
    }

    if !out.contains_key("issued") {
        if let Some(date_str) = obj.get("date").and_then(|v| v.as_str()) {
            out.insert("issued".to_string(), json!({ "literal": date_str }));
        }
    }
    if !out.contains_key("container-title") {
        if let Some(pub_title) = obj.get("publicationTitle").and_then(|v| v.as_str()) {
            out.insert("container-title".to_string(), json!(pub_title));
        }
    }
    if !out.contains_key("id") {
        if let Some(item_key) = obj.get("itemKey").and_then(|v| v.as_str()) {
            out.insert("id".to_string(), json!(item_key));
        }
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;
    use std::time::Instant;

    fn serve_mock_bbt(listener: TcpListener, max_requests: usize, delay_ms: u64) {
        thread::spawn(move || {
            for stream in listener.incoming().take(max_requests) {
                let Ok(mut stream) = stream else { break };
                if delay_ms > 0 {
                    thread::sleep(Duration::from_millis(delay_ms));
                }
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req_str = String::from_utf8_lossy(&buf[..n]);
                let body_str = req_str.split("\r\n\r\n").nth(1).unwrap_or("{}");
                let req: Value = serde_json::from_str(body_str).unwrap_or(json!({}));
                let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let resp_val = match method {
                    "item.search" => json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "result": [{
                            "citekey": "Smith2024",
                            "itemKey": "ZOTKEY01",
                            "type": "article-journal",
                            "title": "Adaptive Mesh Contraction",
                            "creators": [{ "creatorType": "author", "firstName": "Alice", "lastName": "Smith" }],
                            "publicationTitle": "Nature Climate Change",
                            "date": "2024"
                        }]
                    }),
                    "item.export" => {
                        let csl = json!([
                            {
                                "id": "http://zotero.org/users/99/items/ZOTKEY01",
                                "citation-key": "Smith2024",
                                "type": "article-journal",
                                "title": "Adaptive Mesh Contraction",
                                "author": [{ "family": "Smith", "given": "Alice" }],
                                "container-title": "Nature Climate Change",
                                "issued": { "date-parts": [[2024]] }
                            },
                            {
                                "id": "http://zotero.org/users/99/items/ZOTKEY02",
                                "citation-key": "Taylor2023",
                                "type": "book",
                                "title": "Numerical Dynamics",
                                "author": [{ "family": "Taylor", "given": "Bob" }],
                                "issued": { "date-parts": [[2023]] }
                            }
                        ]);
                        json!({
                            "jsonrpc": "2.0",
                            "id": 1,
                            "result": csl.to_string()
                        })
                    }
                    _ => {
                        json!({ "jsonrpc": "2.0", "id": 1, "error": { "code": -32601, "message": "method not found" } })
                    }
                };
                let resp_body = resp_val.to_string();
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                    resp_body.len()
                );
                let _ = stream.write_all(http.as_bytes());
                let _ = stream.flush();
            }
        });
    }

    #[test]
    fn bbt_rpc_mock_server_search_and_export_roundtrip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        serve_mock_bbt(listener, 2, 0);

        let client = BbtClient::new(format!("http://{addr}"), Duration::from_millis(500));
        let hits = client.search_entries("Smith", 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "Smith2024");
        assert_eq!(hits[0].first_author, "Smith");
        assert_eq!(hits[0].year, "2024");

        let resolved = client
            .resolve_citekeys(&["@Taylor2023", "Smith2024"])
            .unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].key, "Taylor2023");
        assert_eq!(resolved[1].key, "Smith2024");
    }

    #[test]
    fn bbt_rpc_offline_closed_port_and_read_timeout_stay_bounded() {
        // Closed ephemeral port fails fast
        let closed_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let closed_addr = closed_listener.local_addr().unwrap();
        drop(closed_listener);

        let offline = BbtClient::new(closed_addr.to_string(), Duration::from_millis(150));
        assert!(offline.resolve_citekeys(&["Smith2024"]).is_err());

        // Slow server hits strict 150ms read timeout
        let slow_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let slow_addr = slow_listener.local_addr().unwrap();
        serve_mock_bbt(slow_listener, 1, 450);

        let client = BbtClient::new(slow_addr.to_string(), Duration::from_millis(150));
        let t0 = Instant::now();
        let res = client.search_entries("Smith", 5);
        assert!(res.is_err());
        assert!(
            t0.elapsed() < Duration::from_millis(400),
            "BBT timeout took too long: {:?}",
            t0.elapsed()
        );
    }

    #[test]
    fn bbt_rpc_decodes_chunked_transfer_encoding_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
            let body = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": [{
                    "citekey": "Chunked2025",
                    "itemKey": "ZOTCHK01",
                    "type": "article-journal",
                    "title": "Chunked Transfer Study",
                    "creators": [{ "creatorType": "author", "firstName": "Grace", "lastName": "Hopper" }],
                    "publicationTitle": "Systems Journal",
                    "date": "2025"
                }]
            })
            .to_string();
            let mid = body.len() / 2;
            let (part1, part2) = body.split_at(mid);
            let payload = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x};ext=1\r\n{part1}\r\n{:x}\r\n{part2}\r\n0\r\n\r\n",
                part1.len(),
                part2.len()
            );
            let _ = stream.write_all(payload.as_bytes());
            let _ = stream.flush();
        });

        let client = BbtClient::new(format!("http://{addr}"), Duration::from_millis(1000));
        let hits = client.search_entries("Chunked", 5).unwrap();
        handle.join().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "Chunked2025");
        assert_eq!(hits[0].first_author, "Hopper");
        assert_eq!(hits[0].year, "2025");
    }

    #[test]
    fn bbt_rpc_incremental_chunked_decoder_handles_split_boundaries_and_many_chunks() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
            let body = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "result": [{
                    "citekey": "SplitChunk2026",
                    "itemKey": "ZOTSPLIT",
                    "type": "article-journal",
                    "title": format!("Incremental Chunk {}", "A".repeat(8192)),
                    "creators": [{ "creatorType": "author", "firstName": "Ada", "lastName": "Lovelace" }],
                    "publicationTitle": "Computing",
                    "date": "2026"
                }]
            })
            .to_string();

            let mut wire = Vec::from(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
                    .as_slice(),
            );
            for chunk in body.as_bytes().chunks(37) {
                wire.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                wire.extend_from_slice(chunk);
                wire.extend_from_slice(b"\r\n");
            }
            wire.extend_from_slice(b"0\r\nX-Trailer: ok\r\n\r\n");

            // Send in tiny 13-byte slices to split across chunk headers, payloads, CRLFs, and trailers.
            for piece in wire.chunks(13) {
                let _ = stream.write_all(piece);
                let _ = stream.flush();
            }
        });

        let client = BbtClient::new(format!("http://{addr}"), Duration::from_millis(2000));
        let hits = client.search_entries("SplitChunk", 5).unwrap();
        handle.join().unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "SplitChunk2026");
        assert_eq!(hits[0].first_author, "Lovelace");
    }

    #[test]
    fn bbt_rpc_rejects_oversized_http_response_by_content_length_and_stream() {
        let cases: Vec<Box<dyn FnOnce(&mut TcpStream) + Send>> = vec![
            Box::new(|stream| {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    MAX_HTTP_RESPONSE_BYTES + 1
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.flush();
            }),
            Box::new(|stream| {
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n",
                    MAX_HTTP_RESPONSE_BYTES + 1
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.flush();
            }),
            Box::new(|stream| {
                let hdr = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n";
                if stream.write_all(hdr.as_bytes()).is_err() {
                    return;
                }
                let block = vec![b'x'; 64 * 1024];
                let mut sent = 0usize;
                while sent <= MAX_HTTP_RESPONSE_BYTES {
                    if stream.write_all(&block).is_err() {
                        break;
                    }
                    sent += block.len();
                }
                let _ = stream.flush();
            }),
        ];

        for send_resp in cases {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            let handle = thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut req_buf = [0u8; 4096];
                let _ = stream.read(&mut req_buf);
                send_resp(&mut stream);
            });

            let client = BbtClient::new(format!("http://{addr}"), Duration::from_millis(3000));
            let err = client.search_entries("Oversized", 5).unwrap_err();
            handle.join().unwrap();
            assert!(
                matches!(err, CiteError::BibParse(_)),
                "expected BibParse cap error, got: {err:?}"
            );
            assert!(
                err.to_string().contains("exceeds maximum allowed"),
                "unexpected error message: {err}"
            );
        }
    }
}
