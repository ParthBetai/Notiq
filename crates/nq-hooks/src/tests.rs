//! Ported from tests/claude-code-hooks.test.cjs (spec §7.1) plus §7.4 extras. Every test uses its own temp dir
//! and an ephemeral port; the real ~/.claude, ~/.codex and port 47823 are never touched.
use super::*;
use crate::server::test_client::{post, status};
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn temp_hub() -> (Arc<Hub>, Monitor, Temp) {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!("nq-hooks-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = Config {
        settings_file: dir.join("claude").join("settings.json"),
        codex_home: dir.join("codex"),
        gemini_home: dir.join("gemini"),
        data_dir: dir.clone(),
        exe: r"C:\Apps\Notiq\Notiq.exe".into(),
    };
    let hub = Arc::new(Hub::new(cfg));
    (hub.clone(), Monitor { hub }, Temp(dir))
}

fn read_json(p: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn view(h: &Hub) -> Provider {
    let mut g = h.lock();
    h.view(&mut g, Agent::Claude, nq_common::now_ms())
}

fn ev(h: &Hub, id: &str, name: &str, extra: Value) {
    let mut e = extra;
    e["session_id"] = id.into();
    e["hook_event_name"] = name.into();
    h.apply(&e, Agent::Claude, None);
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn spawn_post(port: u16, token: &str, body: Value) -> std::thread::JoinHandle<(u16, String)> {
    let token = token.to_string();
    std::thread::spawn(move || post(port, "/notiq-hook", &token, &body))
}

#[test]
fn install_is_idempotent_keeps_user_data_and_uninstall_restores_it() {
    let (hub, _m, t) = temp_hub();
    let file = hub.cfg.settings_file.clone();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let original = json!({"model": "opus", "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo mine"}]}]}});
    std::fs::write(&file, original.to_string()).unwrap();
    assert!(!hub.is_installed(Agent::Claude));
    hub.install(Agent::Claude).unwrap();
    hub.install(Agent::Claude).unwrap(); // twice: no duplicates
    let after = read_json(&file);
    assert_eq!(after["model"], "opus");
    assert_eq!(after["hooks"]["Stop"][0], original["hooks"]["Stop"][0]);
    for e in EVENTS {
        let ours = after["hooks"][e].as_array().unwrap().iter().filter(|g| g["hooks"].as_array().unwrap().iter().any(|h| h["url"].as_str().is_some_and(|u| u.contains(":47823"))));
        assert_eq!(ours.count(), 1, "{e}");
    }
    let perm = &after["hooks"]["PermissionRequest"][0]["hooks"][0];
    assert_eq!(perm["url"], "http://127.0.0.1:47823/notiq-hook?v=5");
    assert_eq!(perm["timeout"], 305);
    assert_eq!(perm["headers"]["X-Notiq-Token"], hub.token.as_str());
    assert_eq!(after["hooks"]["Stop"][2]["hooks"][0]["command"], format!("\"C:\\Apps\\Notiq\\Notiq.exe\" notiq-reply {}", hub.token));
    assert!(hub.is_installed(Agent::Claude));
    assert!(t.0.join("claude").join("settings.json.notiq-backup").exists());
    hub.uninstall(Agent::Claude).unwrap();
    assert_eq!(read_json(&file), original);
    // same key order as the user's file
    assert_eq!(std::fs::read_to_string(&file).unwrap(), serde_json::to_string_pretty(&original).unwrap() + "\n");
}

#[test]
fn broken_json_is_never_overwritten() {
    let (hub, _m, t) = temp_hub();
    let file = hub.cfg.settings_file.clone();
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "{ broken").unwrap();
    assert!(hub.install(Agent::Claude).unwrap_err().contains("not valid JSON"));
    assert!(hub.uninstall(Agent::Claude).unwrap_err().contains("not valid JSON"));
    assert!(Monitor { hub: hub.clone() }.set_model("opus").is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "{ broken");
    assert!(!t.0.join("claude").join("settings.json.notiq-backup").exists());
}

#[test]
fn hook_events_drive_the_traffic_light() {
    let (hub, _m, _t) = temp_hub();
    let send = |name: &str, extra: Value| {
        let mut e = extra;
        e["cwd"] = r"C:\code\app".into();
        ev(&hub, "s1", name, e);
    };
    let finished = || hub.lock().notices.iter().map(|n| n.state.clone()).collect::<Vec<_>>();
    send("UserPromptSubmit", json!({}));
    assert!(!view(&hub).connected); // not installed, server not running
    send("PreToolUse", json!({"tool_name": "Edit", "tool_input": {"file_path": r"C:\code\app\main.js"}}));
    send("PermissionRequest", json!({"tool_name": "Bash"}));
    assert_eq!(finished(), ["question"]);
    assert_eq!(hub.lock().notices[0].title, "Claude Code wants permission");
    send("PostToolUse", json!({}));
    send("Stop", json!({"last_assistant_message": "Done. Shall I run the tests too?"}));
    assert_eq!(finished().last().unwrap(), "question");
    send("UserPromptSubmit", json!({"prompt": "  Fix   the\nbug "}));
    send("Stop", json!({"last_assistant_message": "Everything is fixed."}));
    assert_eq!(finished().last().unwrap(), "done");
    send("UserPromptSubmit", json!({}));
    send("StopFailure", json!({"error_type": "rate_limit"}));
    assert_eq!(finished().last().unwrap(), "error");
    let g = hub.lock();
    let n = g.notices.last().unwrap();
    assert_eq!((n.title.as_str(), n.body.as_str()), ("Claude Code: error", "app: Error: limit reached"));
    assert_eq!(g.sessions["s1"].kind, DetailKind::Error);
    assert_eq!(g.history.len(), 1); // only the turn with a prompt is remembered
    assert_eq!((g.history[0].prompt.as_str(), g.history[0].result.as_str(), g.history[0].project.as_str()), ("Fix the bug", "done", "app"));
    assert!(hub.cfg.data_dir.join("notiq-history.json").exists());
}

#[test]
fn permission_waits_for_the_island_and_a_later_event_releases_it() {
    let (hub, m, _t) = temp_hub();
    hub.install(Agent::Claude).unwrap();
    let port = hub.start_server(0).unwrap();
    let tok = hub.token.clone();
    let asking = {
        let tok = tok.clone();
        std::thread::spawn(move || {
            post(port, "/notiq-hook?v=2", &tok, &json!({"session_id": "p", "cwd": "/w/site", "hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "npm i"}}))
        })
    };
    wait_until("held", || hub.lock().waiting.contains_key("p"));
    let v = view(&hub);
    assert_eq!(v.state, "question");
    assert_eq!(v.permission.unwrap().what, "npm i");
    m.decide("p", true).unwrap();
    let (code, body) = asking.join().unwrap();
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({"hookSpecificOutput": {"hookEventName": "PermissionRequest", "decision": {"behavior": "allow", "updatedInput": {"command": "npm i"}}}})
    );
    assert_eq!(view(&hub).detail_kind, DetailKind::Allowed);
    assert!(m.decide("p", true).unwrap_err().contains("already answered"));

    // Answered in the terminal instead: the next tool event releases the open request with an empty body.
    let second = spawn_post(port, &tok, json!({"session_id": "p", "hook_event_name": "PermissionRequest", "tool_name": "Edit", "tool_input": {"file_path": "/w/a.js"}}));
    wait_until("held again", || hub.lock().waiting.contains_key("p"));
    assert_eq!(post(port, "/notiq-hook", &tok, &json!({"session_id": "p", "hook_event_name": "PostToolUse", "tool_name": "Edit"})), (200, String::new()));
    assert_eq!(second.join().unwrap(), (200, String::new()));
    assert!(view(&hub).permission.is_none());

    // Claude gives up (socket closed): the question disappears.
    let mut raw = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let body = json!({"session_id": "z", "hook_event_name": "PermissionRequest", "tool_name": "Bash", "tool_input": {"command": "rm x"}}).to_string();
    write!(raw, "POST /notiq-hook HTTP/1.1\r\nX-Notiq-Token: {tok}\r\nContent-Length: {}\r\n\r\n{body}", body.len()).unwrap();
    wait_until("held z", || hub.lock().waiting.contains_key("z"));
    drop(raw);
    wait_until("released z", || !hub.lock().waiting.contains_key("z"));
}

#[test]
fn multiple_choice_and_plans_are_answered_from_the_island_and_tools_are_counted() {
    let (hub, m, _t) = temp_hub();
    hub.install(Agent::Claude).unwrap();
    let port = hub.start_server(0).unwrap();
    let tok = hub.token.clone();
    let questions = json!([
        {"question": "Welke kleur?", "header": "Kleur", "multiSelect": false, "options": [{"label": "Blauw", "description": "rustig"}, {"label": "Groen", "description": ""}]},
        {"question": "Welke delen?", "header": "Delen", "multiSelect": true, "options": [{"label": "Knop", "description": ""}, {"label": "Titel", "description": ""}]}
    ]);
    let asking = spawn_post(port, &tok, json!({"session_id": "q", "hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion", "tool_input": {"questions": questions}}));
    wait_until("ask held", || hub.lock().waiting.contains_key("q"));
    let v = view(&hub);
    let ask = v.ask.unwrap();
    assert_eq!(ask.questions.len(), 2);
    assert_eq!(ask.questions[0].options[0].label, "Blauw");
    assert!(ask.questions[1].multi);
    assert_eq!((v.detail_kind, v.question.as_str()), (DetailKind::Ask, "Welke kleur?\nWelke delen?"));
    assert!(m.answer("q", vec![("Welke kleur?".into(), "Blauw".into())]).unwrap_err().contains("every question"));
    let pick = |q: &str, a: &str| (q.to_string(), a.to_string());
    m.answer("q", vec![pick("Welke kleur?", "Blauw"), pick("Welke delen?", "Knop"), pick("Welke delen?", "Titel")]).unwrap();
    let sent: Value = serde_json::from_str(&asking.join().unwrap().1).unwrap();
    assert_eq!(
        sent["hookSpecificOutput"]["decision"],
        json!({"behavior": "allow", "updatedInput": {"questions": questions, "answers": {"Welke kleur?": "Blauw", "Welke delen?": "Knop, Titel"}}})
    );

    let planning = spawn_post(port, &tok, json!({"session_id": "q", "hook_event_name": "PermissionRequest", "tool_name": "ExitPlanMode", "tool_input": {"plan": "# Plan\n- stap 1"}}));
    wait_until("plan held", || hub.lock().waiting.contains_key("q"));
    assert_eq!(view(&hub).plan.as_deref(), Some("# Plan\n- stap 1"));
    m.plan("q", false, "Eerst de tests").unwrap();
    let back: Value = serde_json::from_str(&planning.join().unwrap().1).unwrap();
    assert_eq!(back["hookSpecificOutput"]["decision"]["behavior"], "deny");
    assert!(back["hookSpecificOutput"]["decision"]["message"].as_str().unwrap().contains("Eerst de tests"));
    assert!(m.plan("q", true, "").unwrap_err().contains("no open plan"));

    for tool in ["Read", "Read", "Edit", "Bash"] {
        ev(&hub, "q", "PostToolUse", json!({"tool_name": tool}));
    }
    let want: BTreeMap<String, u32> = [("read", 2), ("edit", 1), ("run", 1)].into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    assert_eq!(view(&hub).stats, want);
    ev(&hub, "q", "UserPromptSubmit", json!({}));
    assert!(view(&hub).stats.is_empty());
}

#[test]
fn seen_quiets_done_error_and_questions_but_not_work_or_open_permissions() {
    let (hub, m, _t) = temp_hub();
    hub.install(Agent::Claude).unwrap();
    hub.start_server(0).unwrap();
    ev(&hub, "g", "Stop", json!({"last_assistant_message": "Done."}));
    ev(&hub, "r", "StopFailure", json!({"error_type": "overloaded"}));
    let v = view(&hub);
    assert_eq!((v.state.as_str(), v.detail.as_str()), ("error", "Error: Claude is overloaded"));
    m.seen();
    let v = view(&hub);
    assert_eq!((v.state.as_str(), v.detail_kind), ("ready", DetailKind::Seen));
    ev(&hub, "w", "UserPromptSubmit", json!({}));
    m.test("demo-perm");
    m.seen();
    assert_eq!(view(&hub).state, "question"); // the held permission outranks running work and stays
    assert_eq!(hub.lock().sessions["w"].state, "running");
}

#[test]
fn status_line_prints_and_forwards_usage_and_never_replaces_your_own() {
    let (hub, _m, _t) = temp_hub();
    hub.install(Agent::Claude).unwrap();
    let port = hub.start_server(0).unwrap();
    let file = hub.cfg.settings_file.clone();
    let settings = read_json(&file);
    let cmd = settings["statusLine"]["command"].as_str().unwrap();
    let (exe, rest) = cmd.rsplit_once("\" ").unwrap();
    assert_eq!(exe, "\"C:\\Apps\\Notiq\\Notiq.exe");
    let tok = rest.strip_prefix("notiq-statusline ").unwrap();
    assert!(tok.len() == 48 && tok.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));

    ev(&hub, "s", "UserPromptSubmit", json!({}));
    let resets = nq_common::now_ms() / 1000 + 3600;
    let input = json!({"session_id": "s", "model": {"display_name": "Opus 4"}, "context_window": {"used_percentage": 8.4},
        "rate_limits": {"five_hour": {"used_percentage": 23.5, "resets_at": resets}, "seven_day": {"used_percentage": 41.2}}});
    assert_eq!(status(port, tok, &input.to_string()), "Notiq · 5h: 24% · week: 41% · context: 8% full");
    let v = view(&hub);
    let u = v.usage.unwrap();
    assert_eq!((u.five_hour_used, u.five_hour_resets_at, u.weekly_used, u.context_used), (24.0, resets, Some(41.0), Some(8.0)));
    assert_eq!(v.model_now, "Opus 4");
    assert!(v.can_jump); // the status line sent its parent pid
    assert_eq!(status(port, tok, "not json"), "Notiq");

    // After its reset time a window reads as 0%; a missing field keeps the old account-wide value.
    hub.apply_usage(&json!({"five_hour": {"used": 90, "resets_at": nq_common::now_ms() / 1000 - 10}}));
    let u = view(&hub).usage.unwrap();
    assert_eq!((u.five_hour_used, u.five_hour_resets_at, u.weekly_used), (0.0, 0, Some(41.0)));

    let own = json!({"type": "command", "command": "echo mijn eigen balk"});
    let mut mine = settings.clone();
    mine["statusLine"] = own.clone();
    std::fs::write(&file, mine.to_string()).unwrap();
    hub.install(Agent::Claude).unwrap();
    hub.uninstall(Agent::Claude).unwrap();
    assert_eq!(read_json(&file)["statusLine"], own);
}

#[test]
fn island_reply_wakes_claude_and_typing_in_the_terminal_cancels_it() {
    let (hub, m, _t) = temp_hub();
    hub.install(Agent::Claude).unwrap();
    let port = hub.start_server(0).unwrap();
    let settings = read_json(&hub.cfg.settings_file);
    let stop = settings["hooks"]["Stop"].as_array().unwrap().iter().flat_map(|g| g["hooks"].as_array().unwrap()).find(|h| h["type"] == "command").unwrap().clone();
    assert_eq!(stop["asyncRewake"], true);
    assert!(stop["command"].as_str().unwrap().contains("notiq-reply"));
    let run = || {
        let tok = hub.token.clone();
        std::thread::spawn(move || server::reply_client(&json!({"session_id": "r", "hook_event_name": "Stop"}).to_string(), &tok, port))
    };

    ev(&hub, "r", "Stop", json!({"last_assistant_message": "Welke kleur wil je?"}));
    let woke = run();
    wait_until("can reply", || view(&hub).can_reply);
    m.reply("r", "Blauw graag").unwrap();
    let (code, stderr) = woke.join().unwrap();
    assert_eq!(code, 2);
    assert_eq!(stderr, "The user answered via the Notiq island: Blauw graag\n");
    assert_eq!(view(&hub).state, "running");

    let cancelled = run();
    wait_until("waiting again", || hub.lock().replies.contains_key("r"));
    ev(&hub, "r", "UserPromptSubmit", json!({}));
    assert_eq!(cancelled.join().unwrap().0, 0);
    assert!(m.reply("r", "te laat").unwrap_err().contains("isn't waiting"));
    assert!(m.reply("r", "   ").unwrap_err().contains("at most 5000"));

    assert_eq!(server::reply_client("{}", &hub.token, port).0, 0); // no session id
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    assert_eq!(server::reply_client(r#"{"session_id":"r"}"#, &hub.token, closed).0, 0); // Notiq not running
}

#[test]
fn server_only_accepts_posts_with_the_right_token() {
    let (hub, _m, _t) = temp_hub();
    hub.install(Agent::Claude).unwrap();
    let port = hub.start_server(0).unwrap();
    let tok = hub.token.clone();
    let body = json!({"session_id": "x", "cwd": "/a/project", "hook_event_name": "UserPromptSubmit"});
    assert_eq!(post(port, "/notiq-hook", "wrong", &body).0, 403);
    assert_eq!(post(port, "/elsewhere", &tok, &body).0, 403);
    assert_eq!(view(&hub).state, "ready");
    assert_eq!(post(port, "/notiq-wait", &tok, &json!({"session_id": ""})).0, 400);
    assert_eq!(post(port, "/notiq-hook", &tok, &body), (200, String::new()));
    let v = view(&hub);
    assert_eq!((v.state.as_str(), v.connected, v.project.as_str(), v.detail.as_str()), ("running", true, "project", "Claude is working"));
}

#[test]
fn codex_hooks_install_detect_and_never_hold() {
    let (hub, _m, _t) = temp_hub();
    let file = hub.cfg.codex_home.join("hooks.json");
    std::fs::create_dir_all(&hub.cfg.codex_home).unwrap();
    std::fs::write(&file, json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo mine"}]}]}}).to_string()).unwrap();
    assert!(!hub.is_installed(Agent::Codex));
    hub.install(Agent::Codex).unwrap();
    hub.install(Agent::Codex).unwrap();
    let c = read_json(&file);
    for e in CODEX_EVENTS {
        let ours = c["hooks"][e].as_array().unwrap().iter().filter(|g| g["hooks"][0]["command"] == hub.codex_command().as_str());
        assert_eq!(ours.count(), 1, "{e}");
    }
    assert_eq!(c["hooks"]["Stop"][0]["hooks"][0]["command"], "echo mine");
    assert!(hub.codex_command().ends_with("\"http://127.0.0.1:47823/notiq-hook?v=5&agent=codex\""));
    assert!(hub.is_installed(Agent::Codex));
    let mut old = c.clone();
    old["hooks"]["Stop"][1]["hooks"][0]["command"] = hub.codex_command().replace("v=5", "v=4").into();
    std::fs::write(&file, old.to_string()).unwrap();
    assert!(!hub.is_installed(Agent::Codex)); // the exact command is required
    hub.install(Agent::Codex).unwrap();

    let port = hub.start_server(0).unwrap();
    let perm = json!({"session_id": "c1", "cwd": "/p/shop", "hook_event_name": "PermissionRequest", "tool_name": "shell", "tool_input": {"command": "ls"}});
    assert_eq!(post(port, "/notiq-hook?v=5&agent=codex", &hub.token, &perm), (200, String::new())); // answered at once
    {
        let g = hub.lock();
        let s = &g.sessions["c1"];
        assert_eq!((s.agent, s.state, s.detail.as_str()), (Agent::Codex, "question", "Needs permission: answer in Codex"));
        assert!(s.permission.is_none() && !g.waiting.contains_key("c1"));
    }
    hub.apply(&json!({"session_id": "c2", "hook_event_name": "Notification", "notification_type": "agent_needs_input"}), Agent::Codex, None);
    assert!(!hub.lock().sessions.contains_key("c2")); // Codex ignores events it doesn't send
    hub.apply(&json!({"session_id": "c3", "hook_event_name": "PreToolUse", "tool_name": "apply_patch"}), Agent::Codex, None);
    {
        let mut g = hub.lock();
        assert_eq!(g.sessions["c3"].detail, "Editing files");
        let v = hub.view(&mut g, Agent::Codex, nq_common::now_ms());
        assert_eq!((v.provider.as_str(), v.connected, v.model.as_str(), v.can_reply), ("codex", true, "", false));
    }
    hub.uninstall(Agent::Codex).unwrap();
    assert_eq!(read_json(&file), json!({"hooks": {"Stop": [{"hooks": [{"type": "command", "command": "echo mine"}]}]}}));
    assert!(hub.lock().sessions.values().all(|s| s.agent == Agent::Claude));
}

#[test]
fn antigravity_hooks_install_translate_and_never_hold() {
    let (hub, _m, _t) = temp_hub();
    let file = hub.cfg.gemini_home.join("config").join("hooks.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mine = json!({"mine": {"enabled": true, "Stop": [{"type": "command", "command": "echo mine"}]}});
    std::fs::write(&file, mine.to_string()).unwrap();
    assert!(!hub.is_installed(Agent::Antigravity));
    hub.install(Agent::Antigravity).unwrap();
    hub.install(Agent::Antigravity).unwrap();
    let c = read_json(&file);
    assert_eq!(c["mine"], mine["mine"]);
    assert_eq!(c["notiq"]["PreToolUse"][0]["matcher"], "*");
    assert_eq!(c["notiq"]["Stop"][0]["command"], hub.antigravity_command().as_str());
    assert!(!std::fs::read(&file).unwrap().starts_with(&[0xef, 0xbb, 0xbf])); // no BOM
    assert!(hub.is_installed(Agent::Antigravity));
    // the user switched the set off: an upgrade (older exe path) rewrites it but keeps it off
    let mut c = read_json(&file);
    c["notiq"]["enabled"] = false.into();
    c["notiq"]["Stop"][0]["command"] = r#""C:\old\Notiq.exe" notiq-antigravity x"#.into();
    std::fs::write(&file, c.to_string()).unwrap();
    assert!(!hub.is_installed(Agent::Antigravity));
    hub.upgrade();
    let c = read_json(&file);
    assert_eq!((c["notiq"]["enabled"].as_bool(), c["notiq"]["Stop"][0]["command"].as_str()), (Some(false), Some(hub.antigravity_command().as_str())));
    assert!(hub.is_installed(Agent::Antigravity));

    let tool = json!({"hookEventName": "PreToolUse", "conversationId": "a1", "workspacePaths": ["C:/code/shop"],
        "toolCall": {"id": "t", "name": "write_to_file", "args": {"TargetFile": "C:/code/shop/app.rs", "CodeContent": "x"}}});
    let e = server::antigravity_event(&tool).unwrap();
    assert_eq!((e["session_id"].as_str(), e["cwd"].as_str(), e["tool_input"]["file_path"].as_str()), (Some("a1"), Some("C:/code/shop"), Some("C:/code/shop/app.rs")));
    let stop = server::antigravity_event(&json!({"hookEventName": "Stop", "conversationId": "a1", "terminationReason": "ERROR", "error": "boom"})).unwrap();
    assert_eq!(stop["hook_event_name"], "StopFailure");
    assert!(server::antigravity_event(&json!({"hookEventName": "Stop"})).is_none());

    let port = hub.start_server(0).unwrap();
    let send = |v: Value| post(port, "/notiq-hook?agent=antigravity", &hub.token, &server::antigravity_event(&v).unwrap());
    send(json!({"hookEventName": "PreInvocation", "conversationId": "a1", "lastUserInput": "Add a cart"}));
    assert_eq!(send(tool.clone()), (200, String::new()));
    send(json!({"hookEventName": "PreInvocation", "conversationId": "a1", "lastUserInput": "Add a cart"})); // next model call, same turn
    {
        let g = hub.lock();
        let s = &g.sessions["a1"];
        assert_eq!((s.agent, s.state, s.project.as_str(), s.prompt.as_str()), (Agent::Antigravity, "running", "shop", "Add a cart"));
        assert_eq!((s.steps.len(), s.detail.as_str()), (1, "Editing app.rs"));
    }
    send(json!({"hookEventName": "Stop", "conversationId": "a1", "terminationReason": "NO_TOOL_CALL"}));
    assert_eq!(hub.lock().notices.last().unwrap().title, "Antigravity is done");
    hub.uninstall(Agent::Antigravity).unwrap();
    assert_eq!(read_json(&file), mine);
    assert!(hub.lock().sessions.is_empty());
}

#[test]
fn editor_extension_state_jobs_and_results() {
    let (hub, _m, _t) = temp_hub();
    let port = hub.start_server(0).unwrap();
    let tok = hub.token.clone();
    assert_eq!(post(port, "/notiq-editor/state", "wrong", &json!({})).0, 403);
    assert_eq!(post(port, "/notiq-editor/state", &tok, &json!({"app": "vscode", "file": "C:/a.rs", "line": 3, "window": "A"})), (200, "{}".into()));
    assert_eq!(hub.lock().editor.as_ref().unwrap()["line"], 3);
    // a background window doesn't replace the window you were in last; that window keeps updating while unfocused
    let state = |w: &str, focused: bool, line: u32| post(port, "/notiq-editor/state", &tok, &json!({"app": "vscode", "file": "C:/a.rs", "line": line, "window": w, "focused": focused}));
    state("B", false, 9);
    assert_eq!(hub.lock().editor.as_ref().unwrap()["window"], "A");
    state("A", false, 4);
    assert_eq!(hub.lock().editor.as_ref().unwrap()["line"], 4);
    state("B", true, 9);
    assert_eq!(hub.lock().editor.as_ref().unwrap()["window"], "B");
    state("A", true, 3);
    assert_eq!(hub.lock().editor.as_ref().unwrap()["window"], "A");
    let poll = |query: &str| {
        let (tok, path) = (tok.clone(), format!("/notiq-editor/jobs?{query}"));
        std::thread::spawn(move || server::test_client::get(port, &path, &tok))
    };
    let edit = || {
        let hub = hub.clone();
        std::thread::spawn(move || hub.editor_edit(None, "C:/a.rs", "a", "b", "typo"))
    };
    let jobs = |(code, body): (u16, String)| {
        assert_eq!(code, 200);
        serde_json::from_str::<Value>(&body).unwrap()["jobs"].as_array().unwrap().clone()
    };

    // A poll that went away (Reload Window) is woken by the edit but leaves the job queued.
    let mut orphan = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(orphan, "GET /notiq-editor/jobs?wait=5&w=A HTTP/1.1\r\nX-Notiq-Token: {tok}\r\nContent-Length: 0\r\n\r\n").unwrap();
    drop(orphan);
    std::thread::sleep(Duration::from_millis(100));
    let waiting = edit();
    std::thread::sleep(Duration::from_millis(100));
    // Two windows poll: the edit goes only to A, whose state Nova used; B times out empty. The result wakes the edit.
    let (a, b) = (poll("wait=5&w=A"), poll("wait=1&w=B"));
    let got = jobs(a.join().unwrap());
    assert_eq!((got.len(), got[0]["window"].as_str(), got[0]["find"].as_str()), (1, Some("A"), Some("a")));
    assert!(jobs(b.join().unwrap()).is_empty());
    post(port, "/notiq-editor/result", &tok, &json!({"id": got[0]["id"], "ok": false, "error": "The text to change wasn't found exactly once."}));
    assert_eq!(waiting.join().unwrap(), Err("The text to change wasn't found exactly once.".into()));
    // a late answer is dropped, not stored forever
    post(port, "/notiq-editor/result", &tok, &json!({"id": got[0]["id"], "ok": true}));
    assert!(hub.lock().editor_results.is_empty());

    // A fix proposed from window B goes back to B, even though Notiq follows A now.
    let b = poll("wait=5&w=B");
    let hub2 = hub.clone();
    let waiting = std::thread::spawn(move || hub2.editor_edit(Some("B"), "C:/b.rs", "x", "y", "typo"));
    let got = jobs(b.join().unwrap());
    assert_eq!((got.len(), got[0]["window"].as_str()), (1, Some("B")));
    post(port, "/notiq-editor/result", &tok, &json!({"id": got[0]["id"], "ok": true}));
    assert_eq!(waiting.join().unwrap(), Ok(()));

    // An older extension polls without a window id and still gets the job.
    let old = poll("wait=5");
    let waiting = edit();
    let got = jobs(old.join().unwrap());
    assert_eq!(got.len(), 1);
    post(port, "/notiq-editor/result", &tok, &json!({"id": got[0]["id"], "ok": true}));
    assert_eq!(waiting.join().unwrap(), Ok(()));
    assert!(jobs(server::test_client::get(port, "/notiq-editor/jobs?wait=0", &tok)).is_empty());
    assert_eq!(server::test_client::get(port, "/notiq-hook", &tok).0, 403); // GET only for the long-poll
}

#[test]
fn old_node_install_is_recognised_and_upgraded() {
    let (hub, _m, _t) = temp_hub();
    let old = "a".repeat(48);
    let http = json!({"hooks": [{"type": "http", "url": "http://127.0.0.1:47823/notiq-hook?v=4", "timeout": 2, "headers": {"X-Notiq-Token": old}}]});
    let v4 = json!({"theme": "dark", "hooks": {
        "Stop": [{"hooks": [{"type": "command", "command": "echo mine"}]}, http,
                 {"hooks": [{"type": "command", "command": format!("node \"C:\\old\\notiq-reply.cjs\" {old}"), "asyncRewake": true, "timeout": 1810}]}],
        "PreToolUse": [http]},
        "statusLine": {"type": "command", "command": format!("node \"C:\\old\\notiq-statusline.cjs\" {old}"), "padding": 0}});
    std::fs::create_dir_all(hub.cfg.settings_file.parent().unwrap()).unwrap();
    std::fs::write(&hub.cfg.settings_file, v4.to_string()).unwrap();
    assert!(!hub.is_installed(Agent::Claude));
    hub.upgrade();
    assert!(hub.is_installed(Agent::Claude));
    let text = std::fs::read_to_string(&hub.cfg.settings_file).unwrap();
    assert!(!text.contains(".cjs") && !text.contains("v=4") && !text.contains(&old));
    let s = read_json(&hub.cfg.settings_file);
    assert_eq!((s["theme"].as_str(), s["hooks"]["Stop"][0]["hooks"][0]["command"].as_str()), (Some("dark"), Some("echo mine")));
    assert_eq!(s["statusLine"]["command"], hub.status_command().as_str());
    assert!(!hub.cfg.codex_home.join("hooks.json").exists()); // nothing of ours there: untouched
}

#[test]
fn model_is_read_and_written() {
    let (hub, m, _t) = temp_hub();
    let model = || {
        let mut g = hub.lock();
        g.model = None;
        hub.model(&mut g)
    };
    assert_eq!(model(), "default");
    m.set_model("opus").unwrap();
    assert_eq!(read_json(&hub.cfg.settings_file)["model"], "opus");
    assert!(m.set_model("gpt-5").unwrap_err().contains("Unknown model"));
    m.set_model("default").unwrap();
    assert!(read_json(&hub.cfg.settings_file).get("model").is_none());
    std::fs::write(&hub.cfg.settings_file, r#"{"model":"claude-x"}"#).unwrap();
    assert_eq!(model(), "custom:claude-x");
}

#[test]
fn edit_preview_and_terminal_output() {
    let (hub, _m, t) = temp_hub();
    let f = t.0.join("app.ts");
    std::fs::write(&f, "a\r\nb\r\nconst total = 0\r\nc").unwrap();
    let path = f.display().to_string();
    let c = code_preview(&json!({"file_path": path, "old_string": "const total = 0", "new_string": "const total = sum(items)\n\n"}), "app.ts");
    assert_eq!(c.start, 3);
    let lines: Vec<(bool, &str)> = c.lines.iter().map(|l| (l.added, l.text.as_str())).collect();
    assert_eq!(lines, [(false, "const total = 0"), (true, "const total = sum(items)"), (true, "")]);
    assert_eq!(code_preview(&json!({"file_path": path, "edits": [{"old_string": "b", "new_string": "B"}]}), "app.ts").start, 2);
    let new = code_preview(&json!({"file_path": "C:\\nope\\new.ts", "content": "1\n2\n3\n4\n5\n6\n7"}), "new.ts");
    assert_eq!((new.start, new.lines.len()), (1, 6));

    ev(&hub, "e", "PreToolUse", json!({"tool_name": "Edit", "tool_input": {"file_path": path, "old_string": "b", "new_string": "B"}}));
    ev(&hub, "e", "PreToolUse", json!({"tool_name": "Bash", "tool_input": {"command": "npm test"}}));
    ev(&hub, "e", "PostToolUseFailure", json!({"tool_name": "Bash", "tool_response": {"stdout": "one\n\ntwo   \nthree\nfour", "stderr": "boom"}}));
    let g = hub.lock();
    let s = &g.sessions["e"];
    assert_eq!((s.files.clone(), s.commands.clone()), (vec!["app.ts".to_string()], vec!["npm test".to_string()]));
    assert_eq!(s.code.as_ref().unwrap().start, 2);
    let run = s.run.as_ref().unwrap();
    assert_eq!((run.out.clone(), run.failed), (vec!["three".to_string(), "four".into(), "boom".into()], true));
    let steps: Vec<(&str, &str)> = s.steps.iter().map(|x| (x.kind.as_str(), x.state.as_str())).collect();
    assert_eq!(steps, [("edit", "running"), ("run", "failed")]);
    assert_eq!(s.detail, "Running a command");
}

#[test]
fn test_mode_scenes() {
    let (hub, m, _t) = temp_hub();
    for kind in [
        "busy", "question", "done", "error", "clear", "demo-busy", "demo-done", "prompt:Hi", "edit:x.ts", "read", "bash", "stop", "limit",
        "usage:85", "demo-perm", "demo-ask", "demo-plan",
    ] {
        m.scene(kind).unwrap();
    }
    assert_eq!(m.scene("nope").unwrap_err(), "Unknown test.");
    {
        let g = hub.lock();
        assert!(g.sessions["notiq-test"].plan.as_deref().unwrap().starts_with("## Dark mode"));
        assert!(g.waiting.contains_key("notiq-test"));
        assert_eq!(g.five_hour.unwrap().used, 85.0);
    }
    m.plan("notiq-test", true, "").unwrap(); // a test-mode request can be answered too
    m.test("done");
    let g = hub.lock();
    assert_eq!(g.sessions["notiq-test"].state, "done");
    assert_eq!(g.history[0].prompt, "Make the button on the homepage blue");
}

#[test]
fn state_serializes_and_subcommands_pass_through() {
    let (hub, _m, _t) = temp_hub();
    let v = serde_json::to_value(hub.snapshot(true)).unwrap();
    assert_eq!(v["providers"][0]["provider"], "claudecode");
    assert_eq!(v["providers"][0]["detail_kind"], "not_connected");
    assert_eq!(v["providers"][1]["provider"], "codex");
    assert_eq!(run_subcommand(&["notiq.exe".into()]), None);
    assert_eq!(run_subcommand(&["notiq.exe".into(), "--settings".into()]), None);
}
