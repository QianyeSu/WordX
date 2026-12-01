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

fn read_http_response(stream: &mut TcpStream) -> Result<Vec<u8>, CiteError> {
    let mut buf = Vec::with_capacity(4096);
    let mut chunk = [0u8; 2048];
    let mut header_end: Option<usize> = None;
    let mut content_length: Option<usize> = None;

    loop {
        if let (Some(hend), Some(clen)) = (header_end, content_length) {
            if buf.len() >= hend + 4 + clen {
                break;
            }
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if header_end.is_none() {
            if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
                header_end = Some(pos);
                let headers = String::from_utf8_lossy(&buf[..pos]);
                let status_ok = headers
                    .lines()
                    .next()
                    .is_some_and(|line| line.contains(" 200 "));
                if !status_ok {
                    let status_line = headers.lines().next().unwrap_or("<empty>");
                    return Err(CiteError::BibParse(format!(
                        "Better BibTeX HTTP error: {status_line}"
                    )));
                }
                for line in headers.lines().skip(1) {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            content_length = v.trim().parse::<usize>().ok();
                        }
                    }
                }
            }
        }
    }

    let hend = header_end.ok_or_else(|| {
        CiteError::BibParse("incomplete HTTP response from Better BibTeX RPC".into())
    })?;
    let body_start = hend + 4;
    let body = if let Some(clen) = content_length {
        let end = (body_start + clen).min(buf.len());
        buf[body_start..end].to_vec()
    } else {
        buf[body_start..].to_vec()
    };
    Ok(body)
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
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
}
