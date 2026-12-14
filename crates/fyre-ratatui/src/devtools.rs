//! Local HTTP/JSON-RPC 2.0 & MCP DevTools server (`FyreDevToolsServer`) backed by
//! `crane_mock_host_start_devtools` / `crane_mock_host_stop_devtools`, zero external deps.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use fyre_bridge::{
    FyreDevToolsInfo, FyreDevToolsOptions, FyreDiagnostic, FyreNodeId, GeometrySnapshot, JsonValue,
    diag_codes, write_json_string,
};

/// Shared live inspection state exposed over [`FyreDevToolsServer`].
#[derive(Default)]
pub struct DevToolsSnapshot {
    pub manifest_json: String,
    pub dom_json: String,
    pub diagnostics: Vec<FyreDiagnostic>,
    pub geometry: Option<Arc<GeometrySnapshot>>,
    pub highlighted_node: Option<FyreNodeId>,
    pub highlight_version: u64,
    pub info: FyreDevToolsInfo,
}

/// Local HTTP/JSON-RPC 2.0 & MCP inspection server bound on `127.0.0.1` for `fyre-ratatui`.
pub struct FyreDevToolsServer {
    addr: SocketAddr,
    info: FyreDevToolsInfo,
    state: Arc<RwLock<DevToolsSnapshot>>,
    running: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FyreDevToolsServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FyreDevToolsServer")
            .field("addr", &self.addr)
            .field("info", &self.info)
            .finish()
    }
}

impl FyreDevToolsServer {
    /// Starts a local HTTP/JSON-RPC DevTools server using `options` and host-provided `host_info`.
    /// Passing `options.port == 0` binds an ephemeral free port on `127.0.0.1`.
    pub fn start(
        options: &FyreDevToolsOptions,
        mut host_info: FyreDevToolsInfo,
        initial_manifest_json: String,
    ) -> Result<Self, FyreDiagnostic> {
        let bind_host = if options.host.trim().is_empty() {
            "127.0.0.1"
        } else {
            options.host.trim()
        };
        let listener = TcpListener::bind((bind_host, options.port)).map_err(|err| {
            FyreDiagnostic::error(
                diag_codes::DEVTOOLS_ERROR,
                format!("Failed to bind FyreDevToolsServer on {bind_host}:{}: {err}", options.port),
            )
        })?;
        let _ = listener.set_nonblocking(true);
        let addr = listener.local_addr().map_err(|err| {
            FyreDiagnostic::error(
                diag_codes::DEVTOOLS_ERROR,
                format!("Failed to resolve DevTools local socket address: {err}"),
            )
        })?;

        host_info.active = true;
        host_info.port = addr.port();
        if host_info.frontend_url.is_empty() || options.port == 0 {
            host_info.frontend_url = format!("http://{}:{}/", addr.ip(), addr.port());
        }
        if host_info.inspector_url.is_empty() || options.port == 0 {
            host_info.inspector_url = format!("http://{}:{}/rpc", addr.ip(), addr.port());
        }
        if options.enable_mcp && (host_info.mcp_url.is_empty() || options.port == 0) {
            host_info.mcp_url = format!("http://{}:{}/mcp", addr.ip(), addr.port());
        }

        let state = Arc::new(RwLock::new(DevToolsSnapshot {
            manifest_json: initial_manifest_json,
            dom_json: "{}".to_owned(),
            diagnostics: Vec::new(),
            geometry: None,
            highlighted_node: None,
            highlight_version: 0,
            info: host_info.clone(),
        }));
        let running = Arc::new(AtomicBool::new(true));

        let worker_state = Arc::clone(&state);
        let worker_running = Arc::clone(&running);
        let worker = thread::spawn(move || {
            while worker_running.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _peer)) => {
                        // On macOS/BSD, accepted sockets inherit O_NONBLOCK from the listener.
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
                        let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                        handle_http_connection(&mut stream, &worker_state);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self { addr, info: host_info, state, running, worker: Some(worker) })
    }

    /// Returns the bound local socket address.
    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the active [`FyreDevToolsInfo`] endpoints.
    #[must_use]
    pub const fn info(&self) -> &FyreDevToolsInfo {
        &self.info
    }

    /// Updates the live DOM, diagnostics, and geometry snapshot served by DevTools.
    pub fn update_snapshot(
        &self,
        dom_json: String,
        diagnostics: Vec<FyreDiagnostic>,
        geometry: Option<Arc<GeometrySnapshot>>,
    ) {
        if let Ok(mut guard) = self.state.write() {
            guard.dom_json = dom_json;
            guard.diagnostics = diagnostics;
            guard.geometry = geometry;
        }
    }

    /// Updates the cached `DialectManifest` JSON exposed at `/manifest` and `Fyre.getManifest`.
    pub fn set_manifest_json(&self, manifest_json: String) {
        if let Ok(mut guard) = self.state.write() {
            guard.manifest_json = manifest_json;
        }
    }

    /// Returns the node currently requested for visual highlight (`NodeHighlightOverlay`), if any.
    #[must_use]
    pub fn highlighted_node(&self) -> Option<FyreNodeId> {
        self.state.read().ok().and_then(|g| g.highlighted_node)
    }

    /// Sets or clears the inspected highlighted node directly.
    pub fn set_highlighted_node(&self, node_id: Option<FyreNodeId>) {
        if let Ok(mut guard) = self.state.write() {
            guard.highlighted_node = node_id;
            guard.highlight_version = guard.highlight_version.wrapping_add(1);
        }
    }

    /// Returns `(latest_version, highlighted_node)` if a highlight update occurred since `seen_version`.
    #[must_use]
    pub fn highlight_update_since(&self, seen_version: u64) -> Option<(u64, Option<FyreNodeId>)> {
        let guard = self.state.read().ok()?;
        (guard.highlight_version != seen_version)
            .then_some((guard.highlight_version, guard.highlighted_node))
    }

    /// Cleanly stops the background HTTP/JSON-RPC listener thread.
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        let _ = TcpStream::connect_timeout(&self.addr, Duration::from_millis(50));
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for FyreDevToolsServer {
    fn drop(&mut self) {
        self.stop();
    }
}

const MAX_DEVTOOLS_REQUEST_BYTES: usize = 1024 * 1024;

fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, String)> {
    let mut raw = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let mut header_end: Option<usize> = None;
    let mut content_length: usize = 0;

    loop {
        if let Some(sep) = header_end
            && raw.len() >= sep + 4 + content_length
        {
            break;
        }
        if raw.len() >= MAX_DEVTOOLS_REQUEST_BYTES {
            break;
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                if header_end.is_none()
                    && let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    header_end = Some(sep);
                    let headers_str = String::from_utf8_lossy(&raw[..sep]);
                    for line in headers_str.lines().skip(1) {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case("content-length")
                            && let Ok(len) = v.trim().parse::<usize>()
                        {
                            content_length = len.min(MAX_DEVTOOLS_REQUEST_BYTES);
                        }
                    }
                    if raw.len() >= sep + 4 + content_length {
                        break;
                    }
                }
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    if raw.is_empty() {
        return None;
    }
    let sep = header_end.unwrap_or(raw.len());
    let headers_str = String::from_utf8_lossy(&raw[..sep]);
    let request_line = headers_str.lines().next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_owned();
    let path = parts.next().unwrap_or("/").to_owned();
    let body = if let Some(h_end) = header_end {
        let body_start = h_end + 4;
        let body_end = if content_length > 0 {
            body_start.saturating_add(content_length).min(raw.len())
        } else {
            raw.len()
        };
        String::from_utf8_lossy(&raw[body_start..body_end])
            .trim()
            .to_owned()
    } else {
        String::new()
    };
    Some((method, path, body))
}

fn handle_http_connection(stream: &mut TcpStream, state: &Arc<RwLock<DevToolsSnapshot>>) {
    let Some((method, path, body)) = read_http_request(stream) else {
        return;
    };

    let (status, resp_body) = match (method.as_str(), path.as_str()) {
        ("GET", "/" | "/json") => {
            let info_json = state.read().map_or_else(
                |_| "{}".to_owned(),
                |g| {
                    let mut m = BTreeMap::new();
                    m.insert("active".to_owned(), JsonValue::Bool(g.info.active));
                    m.insert("dialect".to_owned(), JsonValue::String("ratatui".to_owned()));
                    m.insert(
                        "inspectorUrl".to_owned(),
                        JsonValue::String(g.info.inspector_url.clone()),
                    );
                    m.insert(
                        "frontendUrl".to_owned(),
                        JsonValue::String(g.info.frontend_url.clone()),
                    );
                    m.insert("mcpUrl".to_owned(), JsonValue::String(g.info.mcp_url.clone()));
                    m.insert("port".to_owned(), JsonValue::Number(f64::from(g.info.port)));
                    JsonValue::Object(m).to_json_string()
                },
            );
            ("200 OK", info_json)
        }
        ("GET", "/manifest") => {
            let m = state
                .read()
                .map(|g| g.manifest_json.clone())
                .unwrap_or_else(|_| "{}".to_owned());
            ("200 OK", m)
        }
        ("GET", "/dom") => {
            let d = state
                .read()
                .map(|g| g.dom_json.clone())
                .unwrap_or_else(|_| "{}".to_owned());
            ("200 OK", d)
        }
        ("GET", "/diagnostics") => ("200 OK", diagnostics_to_json(state)),
        ("POST", "/rpc" | "/mcp") => ("200 OK", dispatch_json_rpc(&body, state)),
        _ => ("404 Not Found", "{\"error\":\"not found\"}".to_owned()),
    };

    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn diagnostics_to_json(state: &Arc<RwLock<DevToolsSnapshot>>) -> String {
    let items: Vec<JsonValue> = state
        .read()
        .map(|g| {
            g.diagnostics
                .iter()
                .map(|d| {
                    let mut obj = BTreeMap::new();
                    obj.insert("code".to_owned(), JsonValue::String(d.code.clone()));
                    obj.insert("message".to_owned(), JsonValue::String(d.message.clone()));
                    if let Some(nid) = d.node_id {
                        #[allow(clippy::cast_precision_loss)]
                        obj.insert("nodeId".to_owned(), JsonValue::Number(nid.0 as f64));
                    }
                    JsonValue::Object(obj)
                })
                .collect()
        })
        .unwrap_or_default();
    JsonValue::Array(items).to_json_string()
}

fn dispatch_json_rpc(body: &str, state: &Arc<RwLock<DevToolsSnapshot>>) -> String {
    let Ok(parsed) = JsonValue::parse(body) else {
        return format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":-32700,\"message\":\"{}: invalid JSON-RPC payload\"}}}}",
            diag_codes::DEVTOOLS_ERROR
        );
    };
    let id_json = parsed
        .get("id")
        .map_or_else(|| "null".to_owned(), JsonValue::to_json_string);
    let method = parsed.get("method").and_then(JsonValue::as_str).unwrap_or("");
    let params = parsed.get("params");

    match method {
        "DOM.getDocument" => {
            let dom = state
                .read()
                .map(|g| g.dom_json.clone())
                .unwrap_or_else(|_| "{}".to_owned());
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{dom}}}")
        }
        "Fyre.getManifest" => {
            let manifest = state
                .read()
                .map(|g| g.manifest_json.clone())
                .unwrap_or_else(|_| "{}".to_owned());
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{manifest}}}")
        }
        "Fyre.getDiagnostics" => {
            let diags = diagnostics_to_json(state);
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{diags}}}")
        }
        "Fyre.highlightNode" => {
            let nid = params
                .and_then(|p| p.get("nodeId"))
                .and_then(JsonValue::as_u64)
                .map(FyreNodeId);
            if let Ok(mut guard) = state.write() {
                guard.highlighted_node = nid;
                guard.highlight_version = guard.highlight_version.wrapping_add(1);
            }
            let out_nid = nid.map_or_else(|| "null".to_owned(), |id| id.0.to_string());
            format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{{\"highlightedNodeId\":{out_nid}}}}}"
            )
        }
        "Fyre.getGeometry" => {
            let nid = params
                .and_then(|p| p.get("nodeId"))
                .and_then(JsonValue::as_u64)
                .map(FyreNodeId);
            let geom_json = state.read().ok().and_then(|g| {
                let snap = g.geometry.as_ref()?;
                let id = nid?;
                let rect = snap.layout_box(id)?;
                let mut m = BTreeMap::new();
                m.insert("x".to_owned(), JsonValue::Number(rect.x));
                m.insert("y".to_owned(), JsonValue::Number(rect.y));
                m.insert("width".to_owned(), JsonValue::Number(rect.width));
                m.insert("height".to_owned(), JsonValue::Number(rect.height));
                m.insert("rendered".to_owned(), JsonValue::Bool(snap.is_rendered(id)));
                if let Some(txt) = snap.rendered_text(id) {
                    m.insert("renderedText".to_owned(), JsonValue::String(txt));
                }
                Some(JsonValue::Object(m).to_json_string())
            });
            let res = geom_json.unwrap_or_else(|| "null".to_owned());
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{res}}}")
        }
        "tools/list" => format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"result\":{{\"tools\":[{{\"name\":\"DOM.getDocument\"}},{{\"name\":\"Fyre.getManifest\"}},{{\"name\":\"Fyre.getDiagnostics\"}},{{\"name\":\"Fyre.highlightNode\"}},{{\"name\":\"Fyre.getGeometry\"}}]}}}}"
        ),
        other => {
            let mut msg = String::new();
            write_json_string(&mut msg, &format!("{}: unknown method '{other}'", diag_codes::DEVTOOLS_ERROR));
            format!("{{\"jsonrpc\":\"2.0\",\"id\":{id_json},\"error\":{{\"code\":-32601,\"message\":{msg}}}}}")
        }
    }
}
