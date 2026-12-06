//! Claude Code, Codex and Antigravity hooks → Notiq traffic light. Claude Code posts each hook event to a tiny HTTP
//! server on 127.0.0.1:47823; Codex runs curl.exe, which posts the same events tagged `agent=codex`; Antigravity runs
//! this exe (`notiq-antigravity`), which translates its events and posts them tagged `agent=antigravity`.
//! The same server talks to the Notiq editor extension (VS Code / Antigravity): see [`editor_state`] and [`editor_edit`].
//!
//! Call [`run_subcommand`] first thing in `main` (the agents run this exe as a hook), then [`start`] once.

mod server;
mod settings;
mod text;
mod win;

pub use server::run_subcommand;

use serde_json::{json, Value};
use settings::{ANTIGRAVITY_EVENTS, CODEX_EVENTS, EVENTS};
use std::collections::{BTreeMap, HashMap};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use text::*;

pub(crate) const PORT: u16 = 47823;
const QUESTION_NOTIFICATIONS: [&str; 3] = ["elicitation_dialog", "elicitation_url_dialog", "agent_needs_input"];

// ---------------------------------------------------------------- public types

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Agent {
    #[default]
    Claude,
    Codex,
    Antigravity,
}

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Antigravity];
    /// Short stable key ("claude", "codex", "antigravity"), as in [`Provider::agent`].
    pub fn key(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Antigravity => "antigravity",
        }
    }
    pub fn from_key(key: &str) -> Option<Agent> {
        Agent::ALL.into_iter().find(|a| a.key() == key)
    }
    fn id(self) -> &'static str {
        match self {
            Agent::Claude => "claudecode",
            a => a.key(),
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "Claude Code",
            Agent::Codex => "Codex",
            Agent::Antigravity => "Antigravity",
        }
    }
    fn short(self) -> &'static str {
        match self {
            Agent::Claude => "Claude",
            a => a.name(),
        }
    }
    fn events(self) -> &'static [&'static str] {
        match self {
            Agent::Claude => &EVENTS,
            Agent::Codex => &CODEX_EVENTS,
            Agent::Antigravity => &ANTIGRAVITY_EVENTS,
        }
    }
}

/// What a detail text means, so the UI never matches on display strings
/// (e.g. play the "heart" chime on `Allowed` / `AnswerSent`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DetailKind {
    #[default]
    None,
    Ready,
    Working,
    Tool,
    Permission,
    Ask,
    Plan,
    PermissionInCodex,
    WaitingForYou,
    Question,
    Done,
    Error,
    AnswerSent,
    Allowed,
    Denied,
    Seen,
    NotActive,
    NotConnected,
    Waiting,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct MonitorState {
    pub providers: Vec<Provider>,
    pub history: Vec<HistoryItem>,
    /// Windows notifications to show (§1.14). Filled only in `on_change` pushes, each notice once.
    pub notices: Vec<Notice>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Provider {
    pub provider: String,
    pub name: String,
    pub agent: String,
    pub connected: bool,
    pub state: String,
    pub detail: String,
    pub elapsed_s: u64,
    pub session_id: String,
    pub project: String,
    pub prompt: String,
    /// The end of the agent's last message.
    pub result: String,
    /// settings.json "model" (`default|opus|sonnet|haiku|opusplan|custom:<x>`); '' for Codex.
    pub model: String,
    /// Only while the request is really held (answering it is possible).
    pub permission: Option<Permission>,
    pub ask: Option<Ask>,
    pub plan: Option<String>,
    pub steps: Vec<Step>,
    pub usage: Option<Usage>,
    pub detail_kind: DetailKind,
    pub question: String,
    pub hooks_installed: bool,
    pub available: bool,
    /// The model this session really uses (from the status line).
    pub model_now: String,
    /// Server error, e.g. the port is taken.
    pub error: String,
    pub can_reply: bool,
    pub can_jump: bool,
    pub stats: BTreeMap<String, u32>,
    pub files: Vec<String>,
    pub commands: Vec<String>,
    pub code: Option<Code>,
    pub run: Option<Run>,
    /// Up to 4 sessions, most urgent first.
    pub list: Vec<SessionItem>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Permission {
    /// tool | ask | plan
    pub kind: String,
    pub tool: String,
    pub what: String,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Ask {
    pub questions: Vec<Question>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Question {
    pub question: String,
    pub header: String,
    pub multi: bool,
    pub options: Vec<QOption>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct QOption {
    pub label: String,
    pub description: String,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Step {
    /// running | done | failed
    pub state: String,
    /// read | edit | run | search | web | agent | other
    pub kind: String,
    pub what: String,
    pub tool: String,
    pub label: String,
}

/// Account-wide plan usage from Claude Code's status line. Unknown five-hour usage reads as 0 / 0.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Usage {
    pub five_hour_used: f32,
    /// Unix seconds; 0 = unknown.
    pub five_hour_resets_at: u64,
    pub weekly_used: Option<f32>,
    pub context_used: Option<f32>,
}

#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct HistoryItem {
    pub at: u64,
    pub agent: String,
    pub project: String,
    pub prompt: String,
    /// done | question | error
    pub result: String,
    pub files: Vec<String>,
    pub seconds: u64,
    pub name: String,
    pub cwd: String,
}

/// The code being changed right now (a small red/green diff).
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Code {
    pub file: String,
    pub start: usize,
    pub lines: Vec<CodeLine>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct CodeLine {
    pub added: bool,
    pub text: String,
}

/// The command being run and its last output lines.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Run {
    pub command: String,
    pub out: Vec<String>,
    pub failed: bool,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct SessionItem {
    pub id: String,
    pub project: String,
    pub state: String,
    pub detail: String,
    pub elapsed_s: u64,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Notice {
    pub agent: String,
    pub state: String,
    pub title: String,
    pub body: String,
}

// ---------------------------------------------------------------- internal state

#[derive(Default)]
struct Session {
    id: String,
    agent: Agent,
    state: &'static str,
    detail: String,
    kind: DetailKind,
    question: String,
    permission: Option<Permission>,
    permission_input: Value,
    ask: Option<Vec<Question>>,
    plan: Option<String>,
    started_at: Option<u64>,
    ended_at: Option<u64>,
    updated_at: u64,
    project: String,
    cwd: String,
    prompt: String,
    last_message: String,
    stats: BTreeMap<String, u32>,
    steps: Vec<Step>,
    files: Vec<String>,
    commands: Vec<String>,
    code: Option<Code>,
    run: Option<Run>,
    context: Option<f32>,
    model_name: String,
    pid: Option<u32>,
    window_pid: Option<u32>,
    resolving: Option<u32>,
}

impl Session {
    fn say(&mut self, kind: DetailKind, text: impl Into<String>) {
        self.kind = kind;
        self.detail = text.into();
    }
    fn start(&mut self, now: u64) {
        if self.started_at.is_none() || self.ended_at.is_some() {
            self.started_at = Some(now);
        }
        self.ended_at = None;
    }
    fn elapsed(&self, now: u64) -> u64 {
        self.started_at.map_or(0, |st| self.ended_at.unwrap_or(now).saturating_sub(st) / 1000)
    }
}

/// A held HTTP request. `stream: None` = a test-mode request nobody reads.
struct Waiter {
    id: u64,
    stream: Option<TcpStream>,
}

#[derive(Clone, Copy)]
struct Win {
    used: f32,
    resets_at: Option<u64>,
}

#[derive(Default)]
pub(crate) struct Inner {
    sessions: HashMap<String, Session>,
    /// session id → open PermissionRequest
    waiting: HashMap<String, Waiter>,
    /// session id → open notiq-reply wait
    replies: HashMap<String, Waiter>,
    five_hour: Option<Win>,
    seven_day: Option<Win>,
    history: Vec<HistoryItem>,
    listening: bool,
    server_error: String,
    /// installed-state cache (files are read at most every 5 s)
    checked: Option<Instant>,
    /// per [`Agent::ALL`]
    installed: [bool; 3],
    model: Option<(Instant, String)>,
    notices: Vec<Notice>,
    next_id: u64,
    /// What the editor extension last reported, and when it was last heard from.
    editor: Option<Value>,
    editor_at: Option<Instant>, // when `editor` was last posted by its window
    editor_seen: Option<Instant>,
    /// Edits waiting for the extension, and its answers (job id → None while `editor_edit` waits, then the result).
    editor_jobs: Vec<Value>,
    editor_results: HashMap<String, Option<Result<(), String>>>,
}

impl Inner {
    /// Answer an open permission request. Without a decision the body is empty and Claude falls back to its terminal dialog.
    fn release(&mut self, id: &str, decision: Option<Value>) -> bool {
        let Some(w) = self.waiting.remove(id) else { return false };
        let body = decision.map(|d| json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": d}}).to_string());
        if let Some(s) = &w.stream {
            server::respond(s, 200, body.as_deref());
        }
        true
    }
    /// Answer an open island-reply wait with the text, or cancel it.
    fn answer(&mut self, id: &str, text: Option<&str>) -> bool {
        let Some(w) = self.replies.remove(id) else { return false };
        let body = match text {
            Some(t) => json!({"reply": t}),
            None => json!({"cancel": true}),
        };
        if let Some(s) = &w.stream {
            server::respond(s, 200, Some(&body.to_string()));
        }
        true
    }
    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
}

pub(crate) struct Config {
    settings_file: PathBuf,
    codex_home: PathBuf,
    /// ~/.gemini (Antigravity keeps its hooks in config/hooks.json there)
    gemini_home: PathBuf,
    data_dir: PathBuf,
    /// The exe Claude Code runs for `notiq-reply` / `notiq-statusline`.
    exe: String,
}

impl Config {
    fn real() -> Config {
        let home = nq_common::home_dir();
        Config {
            settings_file: home.join(".claude").join("settings.json"),
            codex_home: std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(".codex")),
            gemini_home: home.join(".gemini"),
            data_dir: nq_common::data_dir(),
            exe: std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
        }
    }
}

pub(crate) struct Hub {
    cfg: Config,
    token: String,
    inner: Mutex<Inner>,
    /// "something changed" → the pump thread (set by `start`).
    tx: OnceLock<Sender<()>>,
    /// Wakes the editor long-poll (new job) and `editor_edit` (new result).
    editor_cv: Condvar,
}

/// `hook-token` (older versions: `claude-code-hook-token`, kept so installed hooks stay valid). The editor extension reads it too.
fn load_token(dir: &Path) -> String {
    let file = dir.join("hook-token");
    for f in [file.clone(), dir.join("claude-code-hook-token")] {
        let Ok(t) = std::fs::read_to_string(&f) else { continue };
        let t = t.trim();
        if t.len() == 48 && t.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            if f != file {
                let _ = nq_common::write_atomic(&file, t.as_bytes());
            }
            return t.to_string();
        }
    }
    let fresh = win::random_hex(24);
    if let Err(e) = nq_common::write_atomic(&file, fresh.as_bytes()) {
        nq_common::log(&format!("nq-hooks: token not saved: {e}"));
    }
    fresh
}

fn question(q: &Value) -> Question {
    let options = q["options"].as_array().into_iter().flatten().take(6);
    Question {
        question: js_string(&q["question"]),
        header: cut(&js_string(&q["header"]), 20),
        multi: truthy(&q["multiSelect"]),
        options: options.map(|o| QOption { label: js_string(&o["label"]), description: js_string(&o["description"]) }).collect(),
    }
}

/// The edit as a small diff; the start line is found in the file (read before the edit, small files only).
fn code_preview(input: &Value, file: &str) -> Code {
    let edit = match input["edits"].as_array() {
        Some(a) => a.first().cloned().unwrap_or(Value::Null),
        None => input.clone(),
    };
    let old = js_string(&edit["old_string"]);
    let removed: Vec<CodeLine> = cut_lines(&old).into_iter().take(3).map(|text| CodeLine { added: false, text }).collect();
    let new = [&edit["new_string"], &edit["content"], &input["content"]].into_iter().find(|v| !v.is_null()).map(js_string).unwrap_or_default();
    let added = cut_lines(&new).into_iter().take(if removed.is_empty() { 6 } else { 3 }).map(|text| CodeLine { added: true, text });
    let path = js_string(&input["file_path"]);
    let small = !old.is_empty() && std::fs::metadata(&path).is_ok_and(|m| m.len() < 2_000_000);
    let start = small
        .then(|| std::fs::read(&path).ok())
        .flatten()
        .and_then(|b| {
            let body = String::from_utf8_lossy(&b);
            body.find(&old).map(|at| body[..at].matches('\n').count() + 1)
        })
        .unwrap_or(1);
    Code { file: file.into(), start, lines: removed.into_iter().chain(added).collect() }
}

fn notice(s: &Session) -> Notice {
    let name = s.agent.name();
    let title = match s.state {
        "question" if s.permission.is_some() => format!("{name} wants permission"),
        "question" => format!("{name} has a question"),
        "done" => format!("{name} is done"),
        _ => format!("{name}: error"),
    };
    let what = if s.question.is_empty() { &s.detail } else { &s.question };
    let project = if s.project.is_empty() { String::new() } else { format!("{}: ", s.project) };
    Notice { agent: s.agent.key().into(), state: s.state.into(), title, body: format!("{project}{}", cut(what, 180)) }
}

fn rank(state: &str) -> u8 {
    match state {
        "question" => 4,
        "error" => 3,
        "running" => 2,
        "done" => 1,
        _ => 0,
    }
}

fn last<T: Clone>(v: &[T], n: usize) -> Vec<T> {
    v[v.len().saturating_sub(n)..].to_vec()
}

impl Hub {
    fn new(cfg: Config) -> Hub {
        let token = load_token(&cfg.data_dir);
        let history = nq_common::load_json(&cfg.data_dir.join("notiq-history.json")).unwrap_or_default();
        Hub { cfg, token, inner: Mutex::new(Inner { history, ..Default::default() }), tx: OnceLock::new(), editor_cv: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        if let Some(tx) = self.tx.get() {
            let _ = tx.send(());
        }
    }

    /// One hook event. `res`: `None` = nobody waits for an answer, `Some(stream)` = a Claude request that may be held
    /// (`Some(None)` = a test-mode request). Returns the waiter id when the request is held.
    fn apply(&self, e: &Value, agent: Agent, res: Option<Option<TcpStream>>) -> Option<u64> {
        let id = e["session_id"].as_str().unwrap_or("");
        let name = e["hook_event_name"].as_str().unwrap_or("");
        let known = agent.events().contains(&name);
        if id.is_empty() || !known {
            return None;
        }
        let res = if agent == Agent::Claude { res } else { None }; // only Claude waits: you answer the others in their own app
        let short = agent.short();
        let tool = e["tool_name"].as_str().unwrap_or("");
        let input = &e["tool_input"];
        let file = basename(&js_string(&input["file_path"]));
        let kind = tool_kind(tool);
        let what = tool_detail(input);
        let code = (name == "PreToolUse" && kind == "edit" && !file.is_empty()).then(|| code_preview(input, &file));
        let now = nq_common::now_ms();

        let mut g = self.lock();
        // A finished tool or turn means the permission was answered elsewhere (terminal, phone).
        // PreToolUse is excluded: parallel tool calls may start while a permission is still open.
        if !matches!(name, "PermissionRequest" | "Notification" | "PreToolUse") {
            g.release(id, None);
        }
        // You typed in the terminal (or the session ended): the island answer is no longer needed.
        if matches!(name, "UserPromptSubmit" | "SessionEnd") {
            g.answer(id, None);
        }
        if name == "SessionEnd" {
            g.sessions.remove(id);
            drop(g);
            self.changed();
            return None;
        }
        let mut s = g.sessions.remove(id).unwrap_or_else(|| Session { id: id.into(), state: "ready", updated_at: now, ..Default::default() });
        s.agent = agent;
        if let Some(cwd) = e["cwd"].as_str() {
            s.project = basename(cwd);
            s.cwd = cwd.into();
        }
        s.updated_at = now;
        let (mut held, mut finished) = (None, false);
        match name {
            "SessionStart" => {
                s.state = "ready";
                s.say(DetailKind::Ready, "Ready for your question");
            }
            // Antigravity reports every model call in a turn (PreInvocation); only the first one starts the turn.
            "UserPromptSubmit" if !(agent == Agent::Antigravity && s.state == "running") => {
                s.started_at = Some(now);
                s.ended_at = None;
                s.state = "running";
                s.say(DetailKind::Working, format!("{short} is working"));
                s.question.clear();
                s.permission = None;
                s.ask = None;
                s.plan = None;
                s.stats.clear();
                s.steps.clear();
                s.files.clear();
                s.commands.clear();
                s.code = None;
                s.run = None;
                s.prompt = one_line(&js_string(&e["prompt"]), 240);
                s.last_message.clear();
            }
            "PreToolUse" => {
                s.start(now);
                if tool != "AskUserQuestion" && tool != "ExitPlanMode" {
                    let step_kind = if kind.is_empty() { "other" } else { kind };
                    s.steps.push(Step { tool: tool.into(), kind: step_kind.into(), label: tool_label(tool, &file, short), what: cut(&what, 120), state: "running".into() });
                    if s.steps.len() > 12 {
                        s.steps.remove(0);
                    }
                    if kind == "edit" && !file.is_empty() && !s.files.contains(&file) {
                        s.files.push(file.clone());
                    }
                    let command = js_string(&input["command"]);
                    if kind == "run" && !command.is_empty() {
                        s.commands.push(cut(&command, 80));
                        s.run = Some(Run { command: cut(&command, 80), out: vec![], failed: false });
                    }
                    if code.is_some() {
                        s.code = code;
                    }
                }
                if !g.waiting.contains_key(id) {
                    s.state = "running";
                    s.say(DetailKind::Tool, tool_label(tool, &file, short));
                    s.question.clear();
                    s.permission = None;
                }
            }
            "PostToolUse" | "PostToolUseFailure" => {
                let failed = name == "PostToolUseFailure";
                s.start(now);
                s.state = "running";
                s.question.clear();
                s.permission = None;
                s.ask = None;
                s.plan = None;
                if !kind.is_empty() {
                    *s.stats.entry(kind.into()).or_default() += 1;
                }
                let step = s.steps.iter().position(|x| x.state == "running" && x.tool == tool).or_else(|| s.steps.iter().position(|x| x.state == "running"));
                if let Some(i) = step {
                    s.steps[i].state = if failed { "failed" } else { "done" }.into();
                }
                if let (Some(run), "run") = (s.run.as_mut(), kind) {
                    let r = &e["tool_response"];
                    let text = match r {
                        Value::String(t) => t.clone(),
                        _ => ["stdout", "stderr", "output"].iter().map(|k| js_string(&r[*k])).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n"),
                    };
                    let lines: Vec<String> = text.split('\n').map(|l| cut(l.trim_end(), 90)).filter(|l| !l.is_empty()).collect();
                    run.out = last(&lines, 3);
                    run.failed = failed;
                }
            }
            "PermissionRequest" => {
                g.release(id, None); // an older open request for this session is stale
                s.permission_input = if input.is_object() { input.clone() } else { json!({}) };
                s.ask = None;
                s.plan = None;
                s.state = "question";
                s.say(DetailKind::Permission, "Needs permission");
                s.permission = Some(Permission { kind: "tool".into(), tool: tool_label(tool, &file, short), what: what.clone() });
                if let (true, Some(qs)) = (tool == "AskUserQuestion", input["questions"].as_array()) {
                    s.ask = Some(qs.iter().take(4).map(question).collect());
                    s.permission = Some(Permission { kind: "ask".into(), tool: format!("{short} asks something"), what: String::new() });
                    s.say(DetailKind::Ask, "Pick an answer");
                } else if tool == "ExitPlanMode" {
                    s.plan = Some(cut(&js_string(&input["plan"]), 20000)).filter(|p| !p.is_empty());
                    s.permission = Some(Permission { kind: "plan".into(), tool: "Plan ready".into(), what: String::new() });
                    s.say(DetailKind::Plan, "Plan ready: approve?");
                }
                s.question = match (&s.ask, &s.plan, &s.permission) {
                    (Some(a), _, _) => a.iter().map(|q| q.question.as_str()).collect::<Vec<_>>().join("\n"),
                    (_, Some(_), _) => format!("{short} made a plan."),
                    (_, _, Some(p)) if p.what.is_empty() => p.tool.clone(),
                    (_, _, Some(p)) => format!("{}:\n{}", p.tool, p.what),
                    _ => String::new(),
                };
                if agent != Agent::Claude {
                    s.say(DetailKind::PermissionInCodex, format!("Needs permission: answer in {short}"));
                    s.permission = None;
                    s.ask = None;
                    s.plan = None;
                }
                if let Some(stream) = res {
                    let wid = g.next_id();
                    g.waiting.insert(id.into(), Waiter { id: wid, stream });
                    held = Some(wid);
                }
                finished = true;
            }
            "Notification" => {
                let nt = e["notification_type"].as_str().unwrap_or("");
                if QUESTION_NOTIFICATIONS.contains(&nt) && s.state != "question" {
                    s.state = "question";
                    s.say(DetailKind::WaitingForYou, "Waiting for you");
                    let msg = js_string(&e["message"]);
                    s.question = if msg.is_empty() { format!("{} needs you.", agent.name()) } else { msg };
                    finished = true;
                }
            }
            "Stop" => {
                let msg = js_string(&e["last_assistant_message"]);
                let asks = asks_user(&msg);
                s.ended_at = Some(now);
                s.state = if asks { "question" } else { "done" };
                s.permission = None;
                s.ask = None;
                s.plan = None;
                for step in s.steps.iter_mut().filter(|x| x.state == "running") {
                    step.state = "done".into();
                }
                s.last_message = tail(&msg, 2000);
                if asks {
                    s.say(DetailKind::Question, "Has a question for you");
                    s.question = s.last_message.clone();
                } else {
                    s.say(DetailKind::Done, "Done");
                    s.question.clear();
                }
                self.remember(&mut g.history, &s, s.state, now);
                finished = true;
            }
            "StopFailure" => {
                s.ended_at = Some(now);
                s.state = "error";
                s.permission = None;
                s.question.clear();
                let t = [&e["error_type"], &e["error"]].into_iter().map(js_string).find(|t| !t.is_empty()).unwrap_or_default();
                s.say(DetailKind::Error, format!("Error: {}", error_label(&t)));
                self.remember(&mut g.history, &s, "error", now);
                finished = true;
            }
            _ => {}
        }
        if finished {
            let n = notice(&s);
            g.notices.push(n);
        }
        g.sessions.insert(id.into(), s);
        drop(g);
        self.changed();
        held
    }

    /// What your AI did (last 40 finished turns, this PC only).
    fn remember(&self, history: &mut Vec<HistoryItem>, s: &Session, result: &str, now: u64) {
        if s.prompt.is_empty() {
            return;
        }
        history.insert(
            0,
            HistoryItem {
                at: now,
                agent: s.agent.key().into(),
                name: s.agent.name().into(),
                project: s.project.clone(),
                cwd: s.cwd.clone(),
                prompt: s.prompt.clone(),
                result: result.into(),
                files: s.files.clone(),
                seconds: s.started_at.map_or(0, |st| (now.saturating_sub(st) + 500) / 1000),
            },
        );
        history.truncate(40);
        let _ = nq_common::save_json(&self.cfg.data_dir.join("notiq-history.json"), history);
    }

    /// From the status line: plan usage is account-wide (an old value is kept when a field is missing), context is per session.
    fn apply_usage(self: &Arc<Self>, d: &Value) {
        let win = |w: &Value| {
            let resets = w["resets_at"].as_f64().or_else(|| w["resets_at"].as_str()?.trim().parse().ok());
            w["used"].as_f64().map(|u| Win { used: u.clamp(0.0, 100.0) as f32, resets_at: resets.filter(|r| *r > 0.0).map(|r| r as u64) })
        };
        let mut g = self.lock();
        if let Some(w) = win(&d["five_hour"]) {
            g.five_hour = Some(w);
        }
        if let Some(w) = win(&d["seven_day"]) {
            g.seven_day = Some(w);
        }
        if let Some(s) = g.sessions.get_mut(&js_string(&d["session_id"])) {
            if let Some(c) = d["context"].as_f64() {
                s.context = Some(c as f32);
            }
            self.learn_pid(s, &d["pid"]);
            if let Some(m) = d["model"].as_str().filter(|m| !m.is_empty()) {
                s.model_name = cut(m, 40); // the model this session really uses
            }
        }
        drop(g);
        self.changed();
    }

    /// notiq-reply is waiting: hold its request until the island answers (or 30 min pass).
    fn hold_reply(self: &Arc<Self>, id: &str, pid: &Value, stream: Option<TcpStream>) -> u64 {
        let mut g = self.lock();
        g.answer(id, None); // an older wait for this session is stale
        let wid = g.next_id();
        g.replies.insert(id.into(), Waiter { id: wid, stream });
        if let Some(s) = g.sessions.get_mut(id) {
            self.learn_pid(s, pid); // for "jump to terminal"
        }
        drop(g);
        self.changed();
        wid
    }

    /// The pid a hook sends is a short-lived helper. Right away, while it still exists, find the window that
    /// really runs the agent (Windows Terminal, VS Code, ...) and remember that one.
    fn learn_pid(self: &Arc<Self>, s: &mut Session, pid: &Value) {
        let Some(pid) = pid.as_u64().filter(|p| *p > 0).and_then(|p| u32::try_from(p).ok()) else { return };
        if s.window_pid.is_some() || s.resolving == Some(pid) {
            return;
        }
        s.pid.get_or_insert(pid);
        s.resolving = Some(pid);
        let (hub, id) = (self.clone(), s.id.clone());
        std::thread::spawn(move || {
            let found = win::window_pid_of(pid);
            let mut g = hub.lock();
            if let Some(s) = g.sessions.get_mut(&id) {
                if let Some(w) = found {
                    s.window_pid = Some(w);
                    s.pid = Some(w);
                }
                if s.resolving == Some(pid) {
                    s.resolving = None;
                }
            }
            drop(g);
            if found.is_some() {
                hub.changed();
            }
        });
    }

    /// One entry for the island: the session that needs you most first.
    fn view(&self, g: &mut Inner, agent: Agent, now: u64) -> Provider {
        if g.checked.is_none_or(|t| t.elapsed() > Duration::from_secs(5)) {
            g.installed = Agent::ALL.map(|a| self.is_installed(a));
            g.checked = Some(Instant::now());
        }
        let hooks = g.installed[agent as usize];
        let model = if agent == Agent::Claude { self.model(g) } else { String::new() };
        let mut list: Vec<&Session> = g.sessions.values().filter(|s| s.agent == agent).collect();
        list.sort_by(|a, b| rank(b.state).cmp(&rank(a.state)).then(b.updated_at.cmp(&a.updated_at)));
        let top = list.first().copied();
        // After its reset time a usage window starts again at 0%.
        let live = |w: Option<Win>| w.map(|w| if w.resets_at.is_some_and(|r| r * 1000 <= now) { Win { used: 0.0, resets_at: None } } else { w });
        let (five, week, context) = (live(g.five_hour), live(g.seven_day), top.and_then(|t| t.context));
        let usage = (five.is_some() || week.is_some() || context.is_some()).then(|| Usage {
            five_hour_used: five.map_or(0.0, |w| w.used),
            five_hour_resets_at: five.and_then(|w| w.resets_at).unwrap_or(0),
            weekly_used: week.map(|w| w.used),
            context_used: context,
        });
        let mut p = Provider {
            provider: agent.id().into(),
            name: agent.name().into(),
            agent: agent.key().into(),
            model,
            hooks_installed: hooks,
            available: match agent {
                Agent::Claude => true,
                Agent::Codex => self.cfg.codex_home.exists(),
                Agent::Antigravity => self.cfg.gemini_home.exists(),
            },
            model_now: top.map(|t| t.model_name.clone()).unwrap_or_default(),
            error: g.server_error.clone(),
            usage,
            ..Default::default()
        };
        if !hooks || !g.listening {
            p.state = "disconnected".into();
            (p.detail_kind, p.detail) = if hooks { (DetailKind::NotActive, "Not active".into()) } else { (DetailKind::NotConnected, "Not connected".into()) };
            return p;
        }
        p.connected = true;
        let Some(top) = top else {
            p.state = "ready".into();
            p.detail_kind = DetailKind::Waiting;
            p.detail = format!("Waiting for {}", agent.name());
            return p;
        };
        let held = g.waiting.contains_key(&top.id);
        p.state = top.state.into();
        p.detail = top.detail.clone();
        p.detail_kind = top.kind;
        p.question = top.question.clone();
        p.elapsed_s = top.elapsed(now);
        p.session_id = top.id.clone();
        p.project = top.project.clone();
        p.prompt = top.prompt.clone();
        p.result = top.last_message.clone();
        if held {
            p.permission = top.permission.clone();
            p.ask = top.ask.clone().map(|questions| Ask { questions });
            p.plan = top.plan.clone();
        }
        p.stats = top.stats.clone();
        p.steps = last(&top.steps, 8);
        p.files = last(&top.files, 8);
        p.commands = last(&top.commands, 3);
        p.code = top.code.clone();
        p.run = top.run.clone();
        p.can_jump = top.pid.is_some();
        p.can_reply = g.replies.contains_key(&top.id) && !held;
        let item = |s: &&Session| SessionItem {
            id: s.id.clone(),
            project: if s.project.is_empty() { agent.name().into() } else { s.project.clone() },
            state: s.state.into(),
            detail: s.detail.clone(),
            elapsed_s: s.elapsed(now),
        };
        p.list = list.iter().take(4).map(item).collect();
        p
    }

    fn snapshot(&self, take_notices: bool) -> MonitorState {
        let mut g = self.lock();
        let now = nq_common::now_ms();
        let providers = Agent::ALL.iter().map(|a| self.view(&mut g, *a, now)).collect();
        let history = g.history.iter().take(12).map(|h| HistoryItem { prompt: cut(&h.prompt, 300), ..h.clone() }).collect();
        let notices = if take_notices { std::mem::take(&mut g.notices) } else { Vec::new() };
        MonitorState { providers, history, notices }
    }
}

// ---------------------------------------------------------------- public API

static HUB: OnceLock<Arc<Hub>> = OnceLock::new();

fn hub() -> Arc<Hub> {
    HUB.get_or_init(|| Arc::new(Hub::new(Config::real()))).clone()
}

#[derive(Clone)]
pub struct Monitor {
    hub: Arc<Hub>,
}

/// Start the hook server (127.0.0.1:47823) and upgrade older installed hooks. `on_change` gets the full state on
/// every change, and about once a second while an agent runs (so the clock ticks). It runs on a background
/// thread. Call once; a second call returns the same monitor without a new callback.
pub fn start(on_change: impl Fn(MonitorState) + Send + Sync + 'static) -> Monitor {
    let hub = hub();
    let (tx, rx) = mpsc::channel();
    if hub.tx.set(tx).is_ok() {
        hub.upgrade();
        hub.start_server(PORT);
        let pump = hub.clone();
        std::thread::spawn(move || loop {
            let dirty = match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(()) => {
                    while rx.try_recv().is_ok() {}
                    true
                }
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            // idle: no snapshot at all (it would re-check the installed hooks); running: once a second for the clock
            if dirty || pump.lock().sessions.values().any(|s| s.state == "running") {
                on_change(pump.snapshot(dirty));
            }
        });
    }
    Monitor { hub }
}

pub fn install(agent: Agent) -> Result<(), String> {
    hub().install(agent)
}

/// Removes only Notiq's hooks (and our status line). Claude: also releases open questions and clears all sessions.
pub fn uninstall(agent: Agent) -> Result<(), String> {
    hub().uninstall(agent)
}

pub fn is_installed(agent: Agent) -> bool {
    hub().is_installed(agent)
}

/// The editor extension counts as connected while it was heard from in the last minute (it long-polls every 25 s).
fn editor_live(g: &Inner) -> bool {
    g.editor_seen.is_some_and(|t| t.elapsed() < Duration::from_secs(60))
}

/// What the Notiq editor extension (VS Code / Antigravity) last reported: app, workspace, file, language, line,
/// selection and diagnostics. `None` while no editor is connected.
pub fn editor_state() -> Option<Value> {
    let h = hub();
    let g = h.lock();
    if editor_live(&g) {
        g.editor.clone()
    } else {
        None
    }
}

/// Ask the editor to replace `find` (it must occur exactly once) with `replace` in `file`, as one undo step, and
/// wait up to a minute for the answer. Blocks: call it from a worker thread.
/// `window` is the editor window the fix was proposed from (`editor_state()["window"]` at that time); with `None`
/// the window Notiq follows now gets it.
pub fn editor_edit(window: Option<&str>, file: &str, find: &str, replace: &str, why: &str) -> Result<(), String> {
    hub().editor_edit(window, file, find, replace, why)
}

impl Hub {
    fn editor_edit(&self, window: Option<&str>, file: &str, find: &str, replace: &str, why: &str) -> Result<(), String> {
        let mut g = self.lock();
        if !editor_live(&g) {
            return Err("No editor is connected. Install the Notiq extension in Settings → AI.".into());
        }
        let id = format!("e{}", g.next_id());
        // Only the window whose state Nova used takes the job (older extensions send no window).
        let window = window.map(Value::from).unwrap_or_else(|| g.editor.as_ref().map_or(Value::Null, |e| e["window"].clone()));
        g.editor_jobs.push(json!({"id": id, "kind": "edit", "file": file, "find": find, "replace": replace, "why": why, "window": window}));
        g.editor_results.insert(id.clone(), None);
        self.editor_cv.notify_all();
        let (mut g, _) = self.editor_cv.wait_timeout_while(g, Duration::from_secs(60), |g| matches!(g.editor_results.get(&id), Some(None))).unwrap_or_else(|e| e.into_inner());
        g.editor_jobs.retain(|j| j["id"] != id.as_str());
        g.editor_results.remove(&id).flatten().unwrap_or_else(|| Err("The editor didn't answer in time. It may still make the change.".into()))
    }
}

impl Monitor {
    pub fn state(&self) -> MonitorState {
        self.hub.snapshot(false)
    }

    /// Allow or deny the open permission request.
    pub fn decide(&self, session_id: &str, allow: bool) -> Result<(), String> {
        let mut g = self.hub.lock();
        let decision = if allow {
            let input = g.sessions.get(session_id).map(|s| s.permission_input.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}));
            json!({"behavior": "allow", "updatedInput": input})
        } else {
            json!({"behavior": "deny", "message": "Denied from Notiq."})
        };
        if !g.release(session_id, Some(decision)) {
            return Err("This question was already answered, maybe in the terminal.".into());
        }
        if let Some(s) = g.sessions.get_mut(session_id) {
            s.permission = None;
            s.question.clear();
            s.state = "running";
            if allow {
                s.say(DetailKind::Allowed, "Allowed, continuing");
            } else {
                s.say(DetailKind::Denied, "Denied");
            }
        }
        drop(g);
        self.hub.changed();
        Ok(())
    }

    /// Answer an AskUserQuestion: (question text, chosen label or own text). Several pairs for the same question
    /// (multi-select) are joined with ", ".
    pub fn answer(&self, session_id: &str, answers: Vec<(String, String)>) -> Result<(), String> {
        let mut g = self.hub.lock();
        let Some(s) = g.sessions.get(session_id) else { return Err("There is no open multiple-choice question.".into()) };
        let Some(ask) = &s.ask else { return Err("There is no open multiple-choice question.".into()) };
        let mut clean = serde_json::Map::new();
        for q in ask {
            let picked: Vec<&str> = answers.iter().filter(|(k, _)| *k == q.question).map(|(_, v)| v.trim()).filter(|v| !v.is_empty()).collect();
            if picked.is_empty() {
                return Err("Pick an answer for every question.".into());
            }
            clean.insert(q.question.clone(), cut(&picked.join(", "), 2000).into());
        }
        let mut input = s.permission_input.as_object().cloned().unwrap_or_default();
        input.insert("answers".into(), clean.into());
        if !g.release(session_id, Some(json!({"behavior": "allow", "updatedInput": input}))) {
            return Err("This question was already answered, maybe in the terminal.".into());
        }
        if let Some(s) = g.sessions.get_mut(session_id) {
            s.permission = None;
            s.ask = None;
            s.question.clear();
            s.state = "running";
            s.say(DetailKind::AnswerSent, "Your answer was sent");
        }
        drop(g);
        self.hub.changed();
        Ok(())
    }

    /// Plan mode (ExitPlanMode): approve the plan, or send it back with your feedback.
    pub fn plan(&self, session_id: &str, approve: bool, feedback: &str) -> Result<(), String> {
        let mut g = self.hub.lock();
        let Some(s) = g.sessions.get(session_id).filter(|s| s.plan.is_some()) else { return Err("There is no open plan.".into()) };
        let note = cut(feedback.trim(), 4000);
        let decision = if approve {
            json!({"behavior": "allow", "updatedInput": Some(s.permission_input.clone()).filter(Value::is_object).unwrap_or_else(|| json!({}))})
        } else if note.is_empty() {
            json!({"behavior": "deny", "message": "The user doesn't want to run the plan yet. Ask what should change."})
        } else {
            json!({"behavior": "deny", "message": format!("The user wants to change the plan: {note}")})
        };
        if !g.release(session_id, Some(decision)) {
            return Err("This plan was already answered, maybe in the terminal.".into());
        }
        if let Some(s) = g.sessions.get_mut(session_id) {
            s.permission = None;
            s.plan = None;
            s.question.clear();
            s.state = "running";
            if approve {
                s.say(DetailKind::Allowed, "Allowed, continuing");
            } else {
                s.say(DetailKind::AnswerSent, "Your answer was sent");
            }
        }
        drop(g);
        self.hub.changed();
        Ok(())
    }

    /// Send a typed answer to the waiting notiq-reply hook; Claude wakes up with it.
    pub fn reply(&self, session_id: &str, text: &str) -> Result<(), String> {
        let clean = text.trim();
        if clean.is_empty() || clean.chars().count() > 5000 {
            return Err("Type an answer of at most 5000 characters.".into());
        }
        let mut g = self.hub.lock();
        if !g.answer(session_id, Some(clean)) {
            return Err("Claude Code isn't waiting for an answer anymore. Type it in the terminal.".into());
        }
        if let Some(s) = g.sessions.get_mut(session_id) {
            s.state = "running";
            s.say(DetailKind::AnswerSent, "Your answer was sent");
            s.question.clear();
            s.started_at = Some(nq_common::now_ms());
            s.ended_at = None;
        }
        drop(g);
        self.hub.changed();
        Ok(())
    }

    /// Bring the terminal (or VS Code) that runs this session to the front.
    pub fn jump(&self, session_id: &str) -> Result<(), String> {
        let pid = self.hub.lock().sessions.get(session_id).and_then(|s| s.pid);
        let Some(pid) = pid else {
            return Err("Notiq doesn't know which window belongs to this session yet. It learns that after Claude's first answer.".into());
        };
        match win::focus_window_of(pid) {
            win::Focus::Front => Ok(()),
            win::Focus::Blocked => Err("Windows didn't let Notiq bring the window to the front. Click the terminal in your taskbar.".into()),
            win::Focus::Missing => {
                // The window was closed: learn it again from the next hook.
                if let Some(s) = self.hub.lock().sessions.get_mut(session_id) {
                    s.window_pid = None;
                    s.pid = None;
                }
                self.hub.changed();
                Err("The terminal window wasn't found. Is it still open?".into())
            }
        }
    }

    /// You looked at it: done, error and plain questions go back to quiet. Open permissions and running work stay.
    pub fn seen(&self) {
        let mut g = self.hub.lock();
        let Inner { sessions, waiting, .. } = &mut *g;
        for s in sessions.values_mut() {
            if matches!(s.state, "done" | "error") || (s.state == "question" && !waiting.contains_key(&s.id)) {
                s.state = "ready";
                s.say(DetailKind::Seen, "Seen");
                s.question.clear();
                s.permission = None;
            }
        }
        drop(g);
        self.hub.changed();
    }

    /// `default | opus | sonnet | haiku | opusplan` into ~/.claude/settings.json ("default" removes the key).
    pub fn set_model(&self, model: &str) -> Result<(), String> {
        self.hub.set_model(model)
    }

    /// Test mode: fake Claude Code events (session `notiq-test`). Kinds: busy, question, done, error, clear,
    /// demo-busy, demo-done, demo-perm, demo-ask, demo-plan, prompt, edit, read, bash, stop, limit, usage.
    /// An argument may follow after a colon, e.g. `usage:85` or `prompt:Fix the login`.
    pub fn test(&self, kind: &str) {
        if let Err(e) = self.scene(kind) {
            nq_common::log(&format!("nq-hooks: {e} ({kind})"));
        }
    }

    fn scene(&self, kind: &str) -> Result<(), String> {
        let (kind, arg) = kind.split_once(':').unwrap_or((kind, ""));
        let or = |default: &str, n: usize| cut(if arg.is_empty() { default } else { arg }, n);
        let with_base = |mut e: Value| {
            e["session_id"] = "notiq-test".into();
            e["cwd"] = r"C:\Test\webshop".into();
            e
        };
        let send = |events: Vec<Value>| {
            for e in events {
                self.hub.apply(&with_base(e), Agent::Claude, None);
            }
        };
        let held = |e: Value| {
            self.hub.apply(&with_base(e), Agent::Claude, Some(None));
        };
        let prompt = |p: &str| json!({"hook_event_name": "UserPromptSubmit", "prompt": p});
        let pre = |tool: &str, input: Value| json!({"hook_event_name": "PreToolUse", "tool_name": tool, "tool_input": input});
        let post = |tool: &str| json!({"hook_event_name": "PostToolUse", "tool_name": tool});
        let stop = |m: &str| json!({"hook_event_name": "Stop", "last_assistant_message": m});
        let tool = |name: &str, input: Value| vec![pre(name, input.clone()), post(name)];
        let src = |f: &str| format!(r"C:\Test\webshop\src\{}", basename(f));
        let limit = json!({"hook_event_name": "StopFailure", "error_type": "rate_limit"});
        match kind {
            "busy" => send(
                [
                    vec![prompt("Make the button on the homepage blue")],
                    tool("Read", json!({"file_path": r"C:\Test\index.html"})),
                    vec![pre("Edit", json!({"file_path": r"C:\Test\knop.css"}))],
                ]
                .concat(),
            ),
            "question" => send(
                [
                    vec![prompt("Make the button nicer")],
                    tool("Read", json!({"file_path": r"C:\Test\knop.css"})),
                    vec![stop("I can make the button blue or green. Which colour do you want?")],
                ]
                .concat(),
            ),
            "done" => send(
                [
                    vec![prompt("Make the button on the homepage blue")],
                    tool("Read", json!({"file_path": r"C:\Test\index.html"})),
                    tool("Edit", json!({"file_path": r"C:\Test\knop.css"})),
                    tool("Bash", json!({"command": "npm test"})),
                    vec![stop("Done! The button is blue now and lights up on hover. All tests pass.")],
                ]
                .concat(),
            ),
            "error" => send(vec![prompt("Put the website online"), limit]),
            "clear" => send(vec![json!({"hook_event_name": "SessionEnd"})]),
            "demo-busy" => send(
                [
                    vec![prompt("Fix the VAT calculation")],
                    tool("Read", json!({"file_path": r"C:\Test\src\checkout.ts"})),
                    vec![pre(
                        "Edit",
                        json!({"file_path": r"C:\Test\src\checkout.ts", "old_string": "const VAT = 0.19\nreturn sum * (1 + VAT)",
                               "new_string": "const VAT = 0.21\nreturn Math.round(sum * (1 + VAT) * 100) / 100"}),
                    )],
                ]
                .concat(),
            ),
            "demo-done" => send(vec![
                post("Edit"),
                pre("Bash", json!({"command": "npm test"})),
                json!({"hook_event_name": "PostToolUse", "tool_name": "Bash",
                       "tool_response": {"stdout": "> webshop@1.0.0 test\nPASS  tests/checkout.test.ts\nTests:  48 passed, 48 total"}}),
                stop("Done! VAT is 21% now and rounds properly. All 48 tests pass."),
            ]),
            "prompt" => send(vec![prompt(&or("Fix the last bug", 200))]),
            "edit" => send(vec![pre(
                "Edit",
                json!({"file_path": src(&or("app.ts", 200)), "old_string": "const total = 0", "new_string": "const total = sum(items)"}),
            )]),
            "read" => send(tool("Read", json!({"file_path": src(&or("app.ts", 200))}))),
            "bash" => send(vec![pre("Bash", json!({"command": or("npm test", 200)}))]),
            "stop" => send(vec![post("Bash"), stop(&or("Done!", 300))]),
            "limit" => send(vec![limit]),
            "usage" => self.hub.apply_usage(&json!({"five_hour": {"used": arg.trim().parse::<f64>().unwrap_or(0.0), "resets_at": nq_common::now_ms() / 1000 + 3600}})),
            "demo-perm" => held(json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": or("npm install stripe", 200)}})),
            "demo-ask" => held(json!({"hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion", "tool_input": {"questions": [{
                "question": "Which colour should the button be?", "header": "Colour", "multiSelect": false,
                "options": [{"label": "Blue", "description": "Calm, matches the logo"}, {"label": "Green", "description": "Stands out more"},
                            {"label": "Orange", "description": "Warm and friendly"}]}]}})),
            "demo-plan" => held(json!({"hook_event_name": "PermissionRequest", "tool_name": "ExitPlanMode", "tool_input": {"plan": or(
                "## Dark mode\n1. Add a theme switch to the header\n2. Save the choice in localStorage\n3. Use CSS variables for every colour\n4. Test both themes",
                4000)}})),
            _ => return Err("Unknown test.".into()),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
