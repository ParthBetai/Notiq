//! The tiny HTTP/1.1 server on 127.0.0.1:47823 (one thread per connection), the hook subcommands that talk to it
//! (`notiq-reply`, `notiq-statusline` for Claude Code, `notiq-antigravity` for Antigravity) and the editor routes.
use crate::text::{cut, js_string, truthy};
use crate::{win, Agent, Hub, PORT};
use serde_json::{json, Value};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::{Duration, Instant};

const ROUTE: &str = "/notiq-hook";
const STATUS_ROUTE: &str = "/notiq-status";
const WAIT_ROUTE: &str = "/notiq-wait";
const EDITOR_STATE: &str = "/notiq-editor/state";
const EDITOR_JOBS: &str = "/notiq-editor/jobs";
const EDITOR_RESULT: &str = "/notiq-editor/result";
const ROUTES: [&str; 6] = [ROUTE, STATUS_ROUTE, WAIT_ROUTE, EDITOR_STATE, EDITOR_JOBS, EDITOR_RESULT];
/// ~1,000,000 chars of UTF-8.
const MAX_BODY: usize = 4_000_000;
const PERMISSION_WAIT: Duration = Duration::from_secs(300);
/// How long an island answer can still wake Claude after it stopped.
const REPLY_WAIT: Duration = Duration::from_secs(1800);

#[derive(Clone, Copy)]
enum Hold {
    Permission,
    Reply,
}

struct Request {
    method: String,
    target: String,
    token: String,
    body: Vec<u8>,
}

/// Write a whole response and close our side. No body = Claude Code continues as normal.
pub(crate) fn respond(stream: &TcpStream, status: u16, body: Option<&str>) {
    let mut s = stream;
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Forbidden",
    };
    let body = body.unwrap_or("");
    let kind = if body.is_empty() { "" } else { "Content-Type: application/json\r\n" };
    let _ = write!(s, "HTTP/1.1 {status} {reason}\r\n{kind}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let _ = s.flush();
    let _ = s.shutdown(Shutdown::Write);
}

fn read_request(mut s: &TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        if buf.len() > 65_536 {
            return None;
        }
        let n = s.read(&mut chunk).ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = std::str::from_utf8(&buf[..end]).ok()?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next()?.split(' ');
    let (method, target) = (first.next()?.to_string(), first.next()?.to_string());
    let (mut len, mut token, mut chunked, mut expect) = (0usize, String::new(), false, false);
    for line in lines {
        let Some((k, v)) = line.split_once(':') else { continue };
        let v = v.trim();
        match k.trim().to_ascii_lowercase().as_str() {
            "content-length" => len = v.parse().ok()?,
            "x-notiq-token" => token = v.to_string(),
            "transfer-encoding" => chunked = !v.eq_ignore_ascii_case("identity"),
            "expect" => expect = v.eq_ignore_ascii_case("100-continue"),
            _ => {}
        }
    }
    // shortcut: chunked bodies are dropped; Claude Code (fetch) and curl --data-binary send Content-Length. Upgrade if a client streams.
    if len > MAX_BODY || chunked {
        return None;
    }
    if expect {
        s.write_all(b"HTTP/1.1 100 Continue\r\n\r\n").ok()?;
    }
    let mut body = buf.split_off(end + 4);
    while body.len() < len {
        let n = s.read(&mut chunk).ok().filter(|n| *n > 0)?;
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(len);
    Some(Request { method, target, token, body })
}

fn token_ok(given: &str, expected: &str) -> bool {
    given.len() == expected.len() && given.bytes().zip(expected.bytes()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
}

impl Hub {
    /// Bind 127.0.0.1:`port` (0 = any, for tests) and serve in the background. Returns the bound port.
    pub(crate) fn start_server(self: &Arc<Self>, port: u16) -> Option<u16> {
        let listener = TcpListener::bind(("127.0.0.1", port));
        let result = listener.as_ref().ok().and_then(|l| l.local_addr().ok()).map(|a| a.port());
        {
            let mut g = self.lock();
            g.listening = result.is_some();
            g.server_error = match &listener {
                Ok(_) => String::new(),
                Err(e) if e.kind() == ErrorKind::AddrInUse => {
                    format!("Notiq is already running somewhere else (port {PORT} is taken). Close the other Notiq.")
                }
                Err(e) => e.to_string(),
            };
        }
        if let Ok(listener) = listener {
            let hub = self.clone();
            std::thread::spawn(move || {
                for stream in listener.incoming().flatten() {
                    let hub = hub.clone();
                    let _ = std::thread::Builder::new().stack_size(256 * 1024).spawn(move || hub.handle(stream));
                }
            });
        }
        self.changed();
        result
    }

    fn handle(self: &Arc<Self>, stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
        let Some(req) = read_request(&stream) else { return };
        let route = req.target.split('?').next().unwrap_or("");
        let method_ok = req.method == "POST" || (req.method == "GET" && route == EDITOR_JOBS);
        if !method_ok || !ROUTES.contains(&route) || !token_ok(&req.token, &self.token) {
            return respond(&stream, 403, None);
        }
        if route.starts_with("/notiq-editor/") {
            return self.editor(route, &req, &stream);
        }
        let Ok(data) = serde_json::from_slice::<Value>(&req.body) else { return respond(&stream, 200, None) };
        let held = match route {
            WAIT_ROUTE => {
                let id = js_string(&data["session_id"]);
                if id.is_empty() {
                    return respond(&stream, 400, None);
                }
                let wid = self.hold_reply(&id, &data["pid"], stream.try_clone().ok());
                Some((Hold::Reply, id, wid))
            }
            STATUS_ROUTE => {
                self.apply_usage(&data);
                None
            }
            _ => {
                let query = req.target.split_once('?').map_or("", |(_, q)| q);
                let agent = query.split('&').find_map(|p| Agent::from_key(p.strip_prefix("agent=")?)).unwrap_or(Agent::Claude);
                let id = js_string(&data["session_id"]);
                self.apply(&data, agent, Some(stream.try_clone().ok())).map(|w| (Hold::Permission, id, w))
            }
        };
        match held {
            Some((hold, id, wid)) => self.watch(hold, &id, wid, stream),
            None => respond(&stream, 200, None),
        }
    }

    /// The editor extension: its state, the edit long-poll (`?wait=` seconds, at most 25) and edit results.
    fn editor(&self, route: &str, req: &Request, stream: &TcpStream) {
        let data: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
        let mut g = self.lock();
        g.editor_seen = Some(Instant::now());
        match route {
            EDITOR_STATE => {
                // Keep the window you were in last: a background window only takes over when it gets focus, or once
                // that window went quiet (closed; windows post at least every 30 s). Older extensions don't say.
                let same = g.editor.as_ref().is_some_and(|e| e["window"] == data["window"]);
                let quiet = g.editor_at.is_none_or(|t| t.elapsed() > Duration::from_secs(75));
                if data.is_object() && (data.get("focused").is_none_or(truthy) || same || quiet) {
                    g.editor = Some(data);
                    g.editor_at = Some(Instant::now());
                }
            }
            EDITOR_RESULT => {
                // Only while editor_edit still waits for this id: a late answer would never be read.
                if let Some(slot) = g.editor_results.get_mut(&js_string(&data["id"])) {
                    let err = cut(&js_string(&data["error"]), 300);
                    let res = if truthy(&data["ok"]) { Ok(()) } else { Err(if err.is_empty() { "The editor couldn't make the change.".into() } else { err }) };
                    *slot = Some(res);
                    self.editor_cv.notify_all();
                }
            }
            _ => {
                let wait = req.target.split_once("wait=").and_then(|(_, w)| w.split('&').next()?.parse::<u64>().ok()).unwrap_or(0).min(25);
                // A job carries the window whose state Nova used; a poller without `w` (an older extension) takes any job.
                let query = req.target.split_once('?').map_or("", |(_, q)| q);
                let w = query.split('&').find_map(|p| p.strip_prefix("w=")).unwrap_or("");
                let mine = |j: &Value| w.is_empty() || j["window"].as_str().is_none_or(|t| t == w);
                let (mut g, _) = self.editor_cv.wait_timeout_while(g, Duration::from_secs(wait), |g| !g.editor_jobs.iter().any(|j| mine(j))).unwrap_or_else(|e| e.into_inner());
                // The extension may have gone while we waited (Reload Window): leave the jobs for the next poller.
                let _ = stream.set_nonblocking(true);
                let gone = match stream.peek(&mut [0u8; 1]) {
                    Ok(n) => n == 0,
                    Err(e) => e.kind() != ErrorKind::WouldBlock,
                };
                let _ = stream.set_nonblocking(false);
                if gone {
                    return;
                }
                g.editor_seen = Some(Instant::now());
                let (jobs, rest): (Vec<Value>, Vec<Value>) = std::mem::take(&mut g.editor_jobs).into_iter().partition(|j| mine(j));
                g.editor_jobs = rest;
                drop(g);
                return respond(stream, 200, Some(&json!({"jobs": jobs}).to_string()));
            }
        }
        drop(g);
        respond(stream, 200, Some("{}"));
    }

    /// A held request: wait until it is answered (we close it), the client goes away, or the wait times out.
    fn watch(&self, hold: Hold, id: &str, wid: u64, stream: TcpStream) {
        let deadline = Instant::now() + if let Hold::Permission = hold { PERMISSION_WAIT } else { REPLY_WAIT };
        let mut buf = [0u8; 256];
        let timed_out = loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break true;
            }
            let _ = stream.set_read_timeout(Some(left));
            match (&stream).read(&mut buf) {
                Ok(0) => break false,
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
                Err(_) => break false,
            }
        };
        let mut g = self.lock();
        let ours = match hold {
            Hold::Permission => g.waiting.get(id),
            Hold::Reply => g.replies.get(id),
        }
        .is_some_and(|w| w.id == wid);
        if !ours {
            return; // already answered, or replaced by a newer request
        }
        match (hold, timed_out) {
            (Hold::Permission, true) => {
                g.release(id, None);
            }
            (Hold::Reply, true) => {
                g.answer(id, None);
            }
            (Hold::Permission, false) => {
                g.waiting.remove(id);
            }
            (Hold::Reply, false) => {
                g.replies.remove(id);
            }
        }
        drop(g);
        self.changed();
    }
}

// ---- clients (the hook subcommands) ----

fn request(port: u16, path: &str, token: &str, body: &str, timeout: Option<Duration>) -> Option<(u16, String)> {
    send("POST", port, path, token, body, timeout)
}

fn send(method: &str, port: u16, path: &str, token: &str, body: &str, timeout: Option<Duration>) -> Option<(u16, String)> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    // Loopback connects finish at once while Notiq runs; when it doesn't, Windows retries the refused connect for ~2 s.
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(250)).ok()?;
    s.set_read_timeout(timeout).ok()?;
    s.set_write_timeout(timeout).ok()?;
    let head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nX-Notiq-Token: {token}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    s.write_all(head.as_bytes()).ok()?;
    s.write_all(body.as_bytes()).ok()?;
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).ok()?;
    let resp = String::from_utf8_lossy(&resp);
    let (head, body) = resp.split_once("\r\n\r\n")?;
    let status = head.split(' ').nth(1)?.parse().ok()?;
    Some((status, body.to_string()))
}

/// notiq-reply: Claude Code's asyncRewake Stop hook. Waits (up to 30 min, server side) for an answer typed in the
/// island. Returns (exit code, stderr): 2 wakes Claude with stderr as the user's message, 0 = nothing to send.
pub(crate) fn reply_client(input: &str, token: &str, port: u16) -> (i32, String) {
    let id = serde_json::from_str::<Value>(input).map(|v| js_string(&v["session_id"])).unwrap_or_default();
    if id.is_empty() {
        return (0, String::new());
    }
    // The parent belongs to Claude Code; Notiq walks up from it to the terminal window ("jump to terminal").
    let body = json!({"session_id": id, "pid": win::parent_pid(std::process::id())}).to_string();
    let reply = request(port, WAIT_ROUTE, token, &body, None)
        .and_then(|(_, b)| serde_json::from_str::<Value>(&b).ok())
        .map(|v| js_string(&v["reply"]).trim().to_string())
        .unwrap_or_default();
    if reply.is_empty() {
        (0, String::new())
    } else {
        (2, format!("The user answered via the Notiq island: {reply}\n"))
    }
}

/// notiq-statusline: returns (the line to print, the usage JSON to post).
pub(crate) fn statusline(input: &str) -> (String, String) {
    let d: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    let pct = |v: &Value| v.as_f64().filter(|f| f.is_finite()).map(|f| (f + 0.5).floor() as i64);
    let window = |w: &Value| {
        let resets = if truthy(&w["resets_at"]) { w["resets_at"].clone() } else { Value::Null };
        truthy(w).then(|| json!({"used": pct(&w["used_percentage"]), "resets_at": resets}))
    };
    let (five, week) = (window(&d["rate_limits"]["five_hour"]), window(&d["rate_limits"]["seven_day"]));
    let model = [&d["model"]["display_name"], &d["model"]["id"]].into_iter().find(|v| truthy(v)).map(js_string).unwrap_or_default();
    let context = pct(&d["context_window"]["used_percentage"]);
    let usage = json!({
        "session_id": d["session_id"].as_str().unwrap_or(""), "pid": win::parent_pid(std::process::id()), "model": model,
        "context": context, "five_hour": five, "seven_day": week,
    });
    let mut parts = vec!["Notiq".to_string()];
    let used = |w: &Option<Value>| w.as_ref().and_then(|w| w["used"].as_i64());
    if let Some(u) = used(&five) {
        parts.push(format!("5h: {u}%"));
    }
    if let Some(u) = used(&week) {
        parts.push(format!("week: {u}%"));
    }
    if let Some(c) = context {
        parts.push(format!("context: {c}% full"));
    }
    (parts.join(" · "), usage.to_string())
}

/// Antigravity's hook input (camelCase) → the Claude-style event `apply` understands. `None` = nothing to report.
pub(crate) fn antigravity_event(v: &Value) -> Option<Value> {
    let id = js_string(&v["conversationId"]);
    if id.is_empty() {
        return None;
    }
    let mut e = json!({"session_id": id});
    if let Some(cwd) = [&v["cwd"], &v["workspacePaths"][0]].into_iter().map(js_string).find(|s| !s.is_empty()) {
        e["cwd"] = cwd.into();
    }
    let name = match v["hookEventName"].as_str().unwrap_or("") {
        "SessionStart" => "SessionStart",
        "PreInvocation" => {
            e["prompt"] = v["lastUserInput"].clone();
            "UserPromptSubmit"
        }
        n @ ("PreToolUse" | "PostToolUse") => {
            let mut input = if v["toolCall"]["args"].is_object() { v["toolCall"]["args"].clone() } else { json!({}) };
            // Antigravity's argument names → the ones the island shows
            for (from, to) in [("TargetFile", "file_path"), ("AbsolutePath", "file_path"), ("CommandLine", "command"), ("Query", "query"), ("Url", "url")] {
                if input[to].is_null() && !input[from].is_null() {
                    input[to] = input[from].clone();
                }
            }
            e["tool_name"] = v["toolCall"]["name"].clone();
            e["tool_input"] = input;
            n
        }
        "Stop" if v["terminationReason"] == "ERROR" => {
            e["error"] = v["error"].clone();
            "StopFailure"
        }
        "Stop" => "Stop",
        _ => return None,
    };
    e["hook_event_name"] = name.into();
    Some(e)
}

/// notiq-antigravity: pass the event on (quickly; Notiq may not be running) and always let Antigravity continue.
fn antigravity_client(input: &str, token: &str, port: u16) -> String {
    let v: Value = serde_json::from_str(input).unwrap_or(Value::Null);
    if let Some(e) = antigravity_event(&v) {
        let _ = request(port, &format!("{ROUTE}?agent=antigravity"), token, &e.to_string(), Some(Duration::from_millis(1500)));
    }
    if v["hookEventName"] == "PostToolUse" { "{}" } else { r#"{"decision":"allow"}"# }.into()
}

fn post_status(body: &str, token: &str, port: u16) {
    // Notiq not running: ignored, the status line still prints.
    let _ = request(port, STATUS_ROUTE, token, body, Some(Duration::from_millis(800)));
}

/// Call first thing in `main`: if `args[1]` is `notiq-reply` or `notiq-statusline`, do that job
/// (read stdin, talk to the running Notiq) and return the exit code; otherwise `None`.
pub fn run_subcommand(args: &[String]) -> Option<i32> {
    let job = args.get(1)?.as_str();
    if !["notiq-reply", "notiq-statusline", "notiq-antigravity"].contains(&job) {
        return None;
    }
    let token = args.get(2).map(String::as_str).unwrap_or("");
    let mut raw = Vec::new();
    let _ = std::io::stdin().read_to_end(&mut raw);
    let input = String::from_utf8_lossy(&raw);
    if job == "notiq-reply" {
        let (code, err) = reply_client(&input, token, PORT);
        let _ = std::io::stderr().write_all(err.as_bytes());
        return Some(code);
    }
    if job == "notiq-antigravity" {
        let _ = writeln!(std::io::stdout(), "{}", antigravity_client(&input, token, PORT));
        return Some(0);
    }
    let (line, body) = statusline(&input);
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
    let _ = out.flush();
    post_status(&body, token, PORT);
    Some(0)
}

#[cfg(test)]
pub(crate) mod test_client {
    use super::*;
    pub(crate) fn post(port: u16, path: &str, token: &str, body: &Value) -> (u16, String) {
        request(port, path, token, &body.to_string(), Some(Duration::from_secs(20))).expect("server answers")
    }
    pub(crate) fn get(port: u16, path: &str, token: &str) -> (u16, String) {
        send("GET", port, path, token, "", Some(Duration::from_secs(20))).expect("server answers")
    }
    pub(crate) fn status(port: u16, token: &str, input: &str) -> String {
        let (line, body) = statusline(input);
        post_status(&body, token, port);
        line
    }
}
