//! ~/.claude/settings.json, ~/.codex/hooks.json and ~/.gemini/config/hooks.json (Antigravity): install, uninstall, detect, model.
//! Our entries are recognised by URL/command substrings, so old v4 installs (node + .cjs scripts) are found and replaced.
use crate::text::{js_string, truthy};
use crate::{Agent, Hub, Inner, PORT};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Bump when the installed hook config changes; older installs are upgraded on start.
pub(crate) const VERSION: u32 = 5;
pub(crate) const EVENTS: [&str; 9] =
    ["UserPromptSubmit", "PreToolUse", "PostToolUse", "PostToolUseFailure", "PermissionRequest", "Notification", "Stop", "StopFailure", "SessionEnd"];
pub(crate) const CODEX_EVENTS: [&str; 7] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "PermissionRequest", "Stop", "SessionEnd"];
/// What `notiq-antigravity` posts (already translated to Claude's names)...
pub(crate) const ANTIGRAVITY_EVENTS: [&str; 6] = ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "StopFailure"];
/// ...and the Antigravity hooks it listens to.
const ANTIGRAVITY_HOOKS: [&str; 5] = ["SessionStart", "PreInvocation", "PreToolUse", "PostToolUse", "Stop"];
/// Antigravity's hooks.json holds named hook sets; ours is this one key, so nothing else is ever touched.
const ANTIGRAVITY_KEY: &str = "notiq";
const MODELS: [&str; 5] = ["default", "opus", "sonnet", "haiku", "opusplan"];
const CLAUDE: &str = "~/.claude/settings.json";
const CODEX: &str = "~/.codex/hooks.json";
const ANTIGRAVITY: &str = "~/.gemini/config/hooks.json";

type Obj = Map<String, Value>;

fn hook_prefix() -> String {
    format!("http://127.0.0.1:{PORT}/notiq-hook")
}
pub(crate) fn hook_url() -> String {
    format!("{}?v={VERSION}", hook_prefix())
}
fn is_reply_hook(h: &Value) -> bool {
    h["type"] == "command" && h["command"].as_str().is_some_and(|c| c.contains("notiq-reply"))
}
fn is_ours(h: &Value) -> bool {
    h["url"].as_str().is_some_and(|u| u.starts_with(&hook_prefix())) || is_reply_hook(h)
}
/// A status line you made yourself is never replaced or removed.
fn is_our_status(line: &Value) -> bool {
    line["command"].as_str().is_some_and(|c| c.contains("notiq-statusline"))
}
fn is_our_codex(h: &Value) -> bool {
    h["type"] == "command" && h["command"].as_str().is_some_and(|c| c.contains(&format!("127.0.0.1:{PORT}/notiq-hook")))
}

fn invalid(label: &str) -> String {
    format!("{label} is not valid JSON. Nothing was changed.")
}

/// Missing file = `{}`. Anything unreadable is an error, and then nothing is ever written.
fn read(path: &Path, label: &str) -> Result<Obj, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Obj::new()),
        Err(_) => return Err(invalid(label)),
    };
    match serde_json::from_str(text.trim_start_matches('\u{feff}')) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err(invalid(label)),
    }
}

/// Backup first (`<file>.notiq-backup`), then an atomic write.
fn write(path: &Path, cfg: &Obj, label: &str) -> Result<(), String> {
    if path.exists() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(".notiq-backup");
        std::fs::copy(path, PathBuf::from(backup)).map_err(|e| format!("Couldn't back up {label}: {e}"))?;
    }
    let mut text = serde_json::to_string_pretty(cfg).map_err(|e| e.to_string())?;
    text.push('\n');
    nq_common::write_atomic(path, text.as_bytes()).map_err(|e| format!("Couldn't write {label}: {e}"))
}

/// Remove our hooks from every event; drop groups, events and `hooks` that end up empty.
fn strip(cfg: &mut Obj, ours: fn(&Value) -> bool) {
    let Some(Value::Object(hooks)) = cfg.get_mut("hooks") else { return };
    hooks.retain(|_, groups| {
        let Value::Array(list) = groups else { return true };
        list.retain_mut(|g| match g.get_mut("hooks") {
            Some(Value::Array(h)) => {
                h.retain(|x| !ours(x));
                !h.is_empty()
            }
            _ => true, // not a hook group we understand: leave it alone
        });
        !list.is_empty()
    });
    if hooks.is_empty() {
        cfg.shift_remove("hooks");
    }
}

fn ours_in<'a>(cfg: &'a Obj, events: &[&str], pred: fn(&Value) -> bool) -> Vec<&'a Value> {
    let groups = events.iter().filter_map(|e| cfg.get("hooks")?.get(*e)?.as_array()).flatten();
    groups.filter_map(|g| g.get("hooks")?.as_array()).flatten().filter(|h| pred(h)).collect()
}

fn push_groups(cfg: &mut Obj, label: &str, events: &[&str], group: impl Fn(&str) -> Value) -> Result<(), String> {
    let hooks = cfg.entry("hooks").or_insert(Value::Null);
    if !truthy(hooks) {
        *hooks = json!({});
    }
    let Value::Object(hooks) = hooks else { return Err(invalid(label)) };
    for e in events {
        let list = hooks.entry(*e).or_insert(Value::Null);
        if !truthy(list) {
            *list = json!([]);
        }
        let Value::Array(list) = list else { return Err(invalid(label)) };
        list.push(group(e));
    }
    Ok(())
}

impl Hub {
    pub(crate) fn reply_command(&self) -> String {
        format!("\"{}\" notiq-reply {}", self.cfg.exe, self.token)
    }
    pub(crate) fn status_command(&self) -> String {
        format!("\"{}\" notiq-statusline {}", self.cfg.exe, self.token)
    }
    /// Codex runs a command per event; curl.exe (in every Windows 10/11) passes the event on.
    pub(crate) fn codex_command(&self) -> String {
        format!(
            "curl.exe -s -m 3 -H \"X-Notiq-Token: {}\" -H \"Content-Type: application/json\" --data-binary @- \"{}&agent=codex\"",
            self.token,
            hook_url()
        )
    }
    fn codex_file(&self) -> PathBuf {
        self.cfg.codex_home.join("hooks.json")
    }
    pub(crate) fn antigravity_command(&self) -> String {
        format!("\"{}\" notiq-antigravity {}", self.cfg.exe, self.token)
    }
    fn antigravity_file(&self) -> PathBuf {
        self.cfg.gemini_home.join("config").join("hooks.json")
    }
    fn antigravity_entry(&self) -> Value {
        let h = json!({"type": "command", "command": self.antigravity_command(), "timeout": 10});
        let mut set = Obj::new();
        set.insert("enabled".into(), true.into());
        for e in ANTIGRAVITY_HOOKS {
            // tool events take matcher groups, the others a plain handler list
            let v = if e.ends_with("ToolUse") { json!([{"matcher": "*", "hooks": [h.clone()]}]) } else { json!([h.clone()]) };
            set.insert(e.into(), v);
        }
        Value::Object(set)
    }
    /// "enabled" is the user's own switch for the set, so it never makes our set look outdated.
    fn antigravity_installed(&self) -> bool {
        let without_enabled = |v: &Value| {
            let mut v = v.clone();
            if let Some(o) = v.as_object_mut() {
                o.shift_remove("enabled");
            }
            v
        };
        read(&self.antigravity_file(), ANTIGRAVITY)
            .is_ok_and(|c| c.get(ANTIGRAVITY_KEY).is_some_and(|s| without_enabled(s) == without_enabled(&self.antigravity_entry())))
    }

    pub(crate) fn is_installed(&self, agent: Agent) -> bool {
        match agent {
            Agent::Claude => self.claude_installed(),
            Agent::Codex => self.codex_installed(),
            Agent::Antigravity => self.antigravity_installed(),
        }
    }

    fn claude_installed(&self) -> bool {
        let Ok(s) = read(&self.cfg.settings_file, CLAUDE) else { return false };
        let list = ours_in(&s, &EVENTS, is_ours);
        let (url, reply) = (hook_url(), self.reply_command());
        let status_ok = match s.get("statusLine") {
            None | Some(Value::Null) => false,
            Some(l) if !is_our_status(l) => true,
            Some(l) => l["command"] == self.status_command().as_str(),
        };
        list.len() == EVENTS.len() + 1
            && list.iter().all(|h| if is_reply_hook(h) { h["command"] == reply.as_str() } else { h["url"] == url.as_str() })
            && status_ok
    }

    fn codex_installed(&self) -> bool {
        let Ok(c) = read(&self.codex_file(), CODEX) else { return false };
        let cmd = self.codex_command();
        let has = |e: &str| {
            let groups = c.get("hooks").and_then(|h| h.get(e)).and_then(Value::as_array);
            groups.into_iter().flatten().any(|g| g["hooks"].as_array().is_some_and(|hs| hs.iter().any(|h| is_our_codex(h) && h["command"] == cmd.as_str())))
        };
        CODEX_EVENTS.iter().all(|e| has(e))
    }

    pub(crate) fn install(&self, agent: Agent) -> Result<(), String> {
        match agent {
            Agent::Claude => {
                let mut s = read(&self.cfg.settings_file, CLAUDE)?;
                strip(&mut s, is_ours);
                let (url, token) = (hook_url(), &self.token);
                push_groups(&mut s, CLAUDE, &EVENTS, |e| {
                    let timeout = if e == "PermissionRequest" { 305 } else { 2 }; // the island waits up to 300 s for an answer
                    json!({"hooks": [{"type": "http", "url": url, "timeout": timeout, "headers": {"X-Notiq-Token": token}}]})
                })?;
                // Answer from the island: runs in the background after Claude stops; exit 2 wakes Claude with your text.
                let reply = json!({"hooks": [{"type": "command", "command": self.reply_command(), "asyncRewake": true, "timeout": 1810}]});
                push_groups(&mut s, CLAUDE, &["Stop"], |_| reply.clone())?;
                if s.get("statusLine").is_none_or(|l| !truthy(l) || is_our_status(l)) {
                    s.insert("statusLine".into(), json!({"type": "command", "command": self.status_command(), "padding": 0}));
                }
                write(&self.cfg.settings_file, &s, CLAUDE)?;
            }
            Agent::Codex => {
                let mut c = read(&self.codex_file(), CODEX)?;
                strip(&mut c, is_our_codex);
                let cmd = self.codex_command();
                push_groups(&mut c, CODEX, &CODEX_EVENTS, |_| {
                    json!({"hooks": [{"type": "command", "command": cmd, "timeout": 5, "async": true, "statusMessage": "Notiq"}]})
                })?;
                write(&self.codex_file(), &c, CODEX)?;
            }
            Agent::Antigravity => {
                let mut c = read(&self.antigravity_file(), ANTIGRAVITY)?;
                let mut entry = self.antigravity_entry();
                if let Some(on) = c.get(ANTIGRAVITY_KEY).and_then(|s| s.get("enabled")) {
                    entry["enabled"] = on.clone(); // keep the user's on/off choice
                }
                c.insert(ANTIGRAVITY_KEY.into(), entry);
                write(&self.antigravity_file(), &c, ANTIGRAVITY)?;
            }
        }
        self.lock().checked = None;
        self.changed();
        Ok(())
    }

    pub(crate) fn uninstall(&self, agent: Agent) -> Result<(), String> {
        let mut g = match agent {
            Agent::Claude => {
                let mut s = read(&self.cfg.settings_file, CLAUDE)?;
                let our_status = s.get("statusLine").is_some_and(is_our_status);
                if !ours_in(&s, &EVENTS, is_ours).is_empty() || our_status {
                    strip(&mut s, is_ours);
                    if our_status {
                        s.shift_remove("statusLine");
                    }
                    write(&self.cfg.settings_file, &s, CLAUDE)?;
                }
                let mut g = self.lock();
                for id in g.waiting.keys().cloned().collect::<Vec<_>>() {
                    g.release(&id, None);
                }
                for id in g.replies.keys().cloned().collect::<Vec<_>>() {
                    g.answer(&id, None);
                }
                g.sessions.clear();
                g
            }
            Agent::Codex => {
                let mut c = read(&self.codex_file(), CODEX)?;
                strip(&mut c, is_our_codex);
                write(&self.codex_file(), &c, CODEX)?;
                let mut g = self.lock();
                g.sessions.retain(|_, s| s.agent != Agent::Codex);
                g
            }
            Agent::Antigravity => {
                let mut c = read(&self.antigravity_file(), ANTIGRAVITY)?;
                if c.shift_remove(ANTIGRAVITY_KEY).is_some() {
                    write(&self.antigravity_file(), &c, ANTIGRAVITY)?;
                }
                let mut g = self.lock();
                g.sessions.retain(|_, s| s.agent != Agent::Antigravity);
                g
            }
        };
        g.checked = None;
        drop(g);
        self.changed();
        Ok(())
    }

    /// On start: an older Notiq install (other version, token or exe path) is rewritten. Errors are ignored.
    pub(crate) fn upgrade(&self) {
        if read(&self.cfg.settings_file, CLAUDE).is_ok_and(|s| !ours_in(&s, &EVENTS, is_ours).is_empty()) && !self.claude_installed() {
            let _ = self.install(Agent::Claude);
        }
        if read(&self.codex_file(), CODEX).is_ok_and(|c| !ours_in(&c, &CODEX_EVENTS, is_our_codex).is_empty()) && !self.codex_installed() {
            let _ = self.install(Agent::Codex);
        }
        if read(&self.antigravity_file(), ANTIGRAVITY).is_ok_and(|c| c.contains_key(ANTIGRAVITY_KEY)) && !self.antigravity_installed() {
            let _ = self.install(Agent::Antigravity);
        }
    }

    /// Which model Claude Code starts with (settings.json "model"), cached for 5 s. 'default' = Claude Code's own choice.
    pub(crate) fn model(&self, g: &mut Inner) -> String {
        if let Some((at, m)) = &g.model {
            if at.elapsed() < Duration::from_secs(5) {
                return m.clone();
            }
        }
        let m = match read(&self.cfg.settings_file, CLAUDE).ok().and_then(|mut s| s.shift_remove("model")) {
            Some(Value::String(m)) if MODELS.contains(&m.as_str()) => m,
            Some(v) if truthy(&v) => format!("custom:{}", js_string(&v)),
            _ => "default".into(),
        };
        g.model = Some((Instant::now(), m.clone()));
        m
    }

    pub(crate) fn set_model(&self, model: &str) -> Result<(), String> {
        if !MODELS.contains(&model) {
            return Err("Unknown model.".into());
        }
        let mut s = read(&self.cfg.settings_file, CLAUDE)?;
        if model == "default" {
            s.shift_remove("model");
        } else {
            s.insert("model".into(), model.into());
        }
        write(&self.cfg.settings_file, &s, CLAUDE)?;
        self.lock().model = Some((Instant::now(), model.into()));
        self.changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_drops_emptied_groups_events_and_hooks() {
        let mut s = json!({"a": 1, "hooks": {
            "Stop": [{"hooks": [{"type": "http", "url": "http://127.0.0.1:47823/notiq-hook?v=3"}]}, {"matcher": "x", "hooks": [{"type": "command", "command": "echo mine"}, {"type": "command", "command": "node \"C:\\x\\notiq-reply.cjs\" abc"}]}],
            "PreToolUse": [{"hooks": [{"type": "http", "url": "http://127.0.0.1:47823/notiq-hook"}]}]
        }});
        let obj = s.as_object_mut().unwrap();
        strip(obj, is_ours);
        assert_eq!(s, json!({"a": 1, "hooks": {"Stop": [{"matcher": "x", "hooks": [{"type": "command", "command": "echo mine"}]}]}}));
        let mut t = json!({"hooks": {"Stop": [{"hooks": [{"type": "http", "url": "http://127.0.0.1:47823/notiq-hook?v=4"}]}]}, "b": 2});
        strip(t.as_object_mut().unwrap(), is_ours);
        assert_eq!(t, json!({"b": 2}));
    }
}
