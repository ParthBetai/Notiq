//! Pure text helpers ported from claude-code-hooks.cjs and ai-monitor-model.cjs.
use serde_json::Value;

/// First `n` chars (JS `slice(0, n)`).
pub(crate) fn cut(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

/// JS `String(v || '')` for the JSON values hooks send.
pub(crate) fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(true) => "true".into(),
        _ => String::new(),
    }
}

/// JS truthiness.
pub(crate) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// Node's `path.win32.basename`: last part after `\` or `/`.
pub(crate) fn basename(p: &str) -> String {
    p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_string()
}

/// Groups for "what Claude did" (read 3 · edited 2 · ran 1 ...).
pub(crate) fn tool_kind(tool: &str) -> &'static str {
    let any = |names: &[&str]| names.iter().any(|n| tool.eq_ignore_ascii_case(n));
    match tool {
        "Read" => "read",
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => "edit",
        "Grep" | "Glob" => "search",
        "WebSearch" | "WebFetch" => "web",
        "Agent" | "Task" => "agent",
        _ if any(&["Bash", "PowerShell", "shell", "exec_command", "local_shell", "unified_exec", "run_command"]) => "run",
        _ if any(&["apply_patch", "write_to_file", "replace_file_content", "multi_replace_file_content"]) => "edit",
        // Antigravity
        _ if any(&["view_file", "view_file_outline", "view_code_item", "list_dir"]) => "read",
        _ if any(&["grep_search", "find_by_name", "codebase_search"]) => "search",
        _ if any(&["search_web", "read_url_content"]) => "web",
        _ => "",
    }
}

/// What the agent is doing right now, e.g. "Editing main.rs".
pub(crate) fn tool_label(tool: &str, file: &str, who: &str) -> String {
    let f = if file.is_empty() { "a file" } else { file };
    let any = |names: &[&str]| names.iter().any(|n| tool.eq_ignore_ascii_case(n));
    match tool {
        "Read" => format!("Reading {f}"),
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => format!("Editing {f}"),
        "Bash" | "PowerShell" => "Running a command".into(),
        "Grep" | "Glob" => "Searching the code".into(),
        "WebSearch" | "WebFetch" => "Searching the web".into(),
        "Agent" | "Task" => "Starting a helper".into(),
        "" => format!("{who} is working"),
        _ if any(&["shell", "exec_command", "local_shell", "unified_exec", "run_command"]) => "Running a command".into(), // Codex, Antigravity
        _ if any(&["apply_patch"]) => "Editing files".into(),
        _ if any(&["write_to_file", "replace_file_content", "multi_replace_file_content"]) => format!("Editing {f}"),
        _ if any(&["view_file", "view_file_outline", "view_code_item"]) => format!("Reading {f}"),
        _ if any(&["grep_search", "find_by_name", "codebase_search", "list_dir"]) => "Searching the code".into(),
        _ if any(&["search_web", "read_url_content"]) => "Searching the web".into(),
        _ => format!("Using {tool}"),
    }
}

/// What exactly will happen, so you can judge before allowing.
pub(crate) fn tool_detail(input: &Value) -> String {
    let text = ["command", "file_path", "url", "query", "pattern"].iter().map(|k| js_string(&input[*k])).find(|s| !s.is_empty());
    cut(&text.unwrap_or_default(), 300)
}

/// The end of a long message, starting at a whole line where possible.
pub(crate) fn tail(text: &str, max: usize) -> String {
    let clean = text.trim();
    let n = clean.chars().count();
    if n <= max {
        return clean.to_string();
    }
    let cut: String = clean.chars().skip(n - max).collect();
    match cut.find('\n') {
        Some(i) if i > 0 && 2 * cut[..i].chars().count() < max => format!("…{}", &cut[i + 1..]),
        _ => format!("…{cut}"),
    }
}

pub(crate) fn error_label(kind: &str) -> String {
    match kind {
        "rate_limit" => "limit reached",
        "overloaded" => "Claude is overloaded",
        "authentication_failed" => "not logged in",
        "billing_error" => "billing problem",
        "server_error" => "server error",
        "max_output_tokens" => "answer too long",
        "" => "unknown",
        other => other,
    }
    .to_string()
}

/// Whitespace collapsed, trimmed, first `n` chars.
pub(crate) fn one_line(s: &str, n: usize) -> String {
    cut(&s.split_whitespace().collect::<Vec<_>>().join(" "), n)
}

/// Diff preview lines: tabs become 2 spaces, 90 chars max, blank lines dropped only at the start and end.
pub(crate) fn cut_lines(text: &str) -> Vec<String> {
    let all: Vec<String> = text.split('\n').map(|l| cut(&l.replace('\t', "  "), 90)).collect();
    let n = all.len();
    all.into_iter().enumerate().filter(|(i, l)| !l.trim().is_empty() || (*i > 0 && *i + 1 < n)).map(|(_, l)| l).collect()
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// questionFrom(): does Claude's last message ask the user something? Conservative: only the closing lines
/// count, and examples, quotes and code are no proof. The Dutch tokens match Claude's output, not UI text.
pub(crate) fn asks_user(text: &str) -> bool {
    let clean = text.replace('\r', "");
    let mut fenced = false;
    let lines: Vec<&str> = clean
        .trim()
        .split('\n')
        .map(str::trim)
        .filter(|l| {
            if l.starts_with("```") {
                fenced = !fenced;
                return false;
            }
            !l.is_empty() && !fenced
        })
        .collect();
    let tail = &lines[lines.len().saturating_sub(3)..];
    tail.iter().any(|l| asks(l)) || tail.last().is_some_and(|l| invites(l))
}

fn asks(l: &str) -> bool {
    if !l.trim_end_matches(['*', '_']).trim_end().ends_with('?') {
        return false;
    }
    let low = l.to_ascii_lowercase();
    let example = low.starts_with(['>', '`'])
        || low.strip_prefix('*').unwrap_or(&low).starts_with("voorbeeld")
        || low.starts_with("example")
        || low.strip_prefix("vraag ").is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()));
    const WORDS: [&str; 23] = [
        "jij", "je", "jouw", "u", "uw", "wil", "wilt", "welke", "wat", "hoe", "kan", "kun", "zou", "kies", "you", "your", "would",
        "which", "what", "how", "can", "should", "shall", // "do you" is covered by "you"
    ];
    !example && low.split(|c: char| !is_word(c)).any(|w| WORDS.contains(&w))
}

fn invites(l: &str) -> bool {
    let plain: String = l.chars().filter(|c| !matches!(c, '*' | '_' | '`')).collect();
    let p = plain.trim().to_ascii_lowercase();
    const START: [&str; 13] = [
        "typ", "kies", "zeg", "antwoord", "laat weten", "laat me weten", "laat het weten", "type", "pick", "choose", "reply", "let me know",
        "tell me",
    ];
    const END: [&str; 7] = ["zeg het", "zeg het maar", "laat weten", "laat het weten", "laat me weten", "laat het me weten", "let me know"];
    let starts = START.iter().any(|w| p.strip_prefix(w).is_some_and(|rest| !rest.starts_with(is_word)));
    let ends = |s: &str| END.iter().any(|w| s.strip_suffix(w).is_some_and(|before| !before.ends_with(is_word)));
    starts || ends(&p) || p.strip_suffix(['.', '!']).is_some_and(ends)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_tables() {
        for (tool, kind, label) in [
            ("Read", "read", "Reading main.rs"),
            ("Edit", "edit", "Editing main.rs"),
            ("MultiEdit", "edit", "Editing main.rs"),
            ("Bash", "run", "Running a command"),
            ("PowerShell", "run", "Running a command"),
            ("exec_command", "run", "Running a command"),
            ("Shell", "run", "Running a command"),
            ("apply_patch", "edit", "Editing files"),
            ("Grep", "search", "Searching the code"),
            ("WebFetch", "web", "Searching the web"),
            ("Task", "agent", "Starting a helper"),
            ("mcp__x", "", "Using mcp__x"),
            ("", "", "Codex is working"),
        ] {
            assert_eq!(tool_kind(tool), kind, "{tool}");
            assert_eq!(tool_label(tool, "main.rs", "Codex"), label, "{tool}");
        }
        assert_eq!(tool_label("Read", "", "Claude"), "Reading a file");
        assert_eq!(tool_label("bash", "", "Claude"), "Using bash"); // the original label regex is case-sensitive here
        assert_eq!(tool_detail(&serde_json::json!({"file_path": "/a/b.rs", "url": "x"})), "/a/b.rs");
        assert_eq!(basename(r"C:\code\app"), "app");
        assert_eq!(basename("/w/a.js"), "a.js");
    }

    #[test]
    fn tail_cuts_at_a_line_in_the_first_half() {
        assert_eq!(tail("  short  ", 10), "short");
        assert_eq!(tail("aaaa\nbbbbbbbbbb", 12), "…bbbbbbbbbb"); // cut = "a\nbbbbbbbbbb", newline at 1 < 6
        assert_eq!(tail("abcdefghij\nxy", 10), "…defghij\nxy"); // newline at 7, past the first half: keep the raw cut
    }

    #[test]
    fn labels_and_lines() {
        assert_eq!(error_label("rate_limit"), "limit reached");
        assert_eq!(error_label("overloaded"), "Claude is overloaded");
        assert_eq!(error_label("weird"), "weird");
        assert_eq!(error_label(""), "unknown");
        assert_eq!(cut_lines("\n a\n\n\tb\n"), vec![" a", "", "  b"]);
        assert_eq!(cut_lines(""), Vec::<String>::new());
        assert_eq!(one_line("  fix \n the\tbug ", 240), "fix the bug");
    }

    #[test]
    fn question_detection() {
        for yes in [
            "Welke kleur wil je gebruiken?",
            "Wat wil je dat ik doe?\n\n1. Skill\n2. Lade\n\nTyp gewoon **1** of **2**.",
            "Klaar.\n\nWil je dat ik ook de tests draai?\n\nDan weet je zeker dat alles werkt.",
            "Het staat klaar. Zeg het maar.",
            "Klaar. Wil je dat ik ook de tests draai?",
            "Which colour would you like?**",
            "Done. Let me know!",
        ] {
            assert!(asks_user(yes), "{yes}");
        }
        for no in [
            "Voorbeeld: welke kleur wil je?",
            "> Welke kleur wil je?",
            "Wil je dit?\n\n- regel 1\n- regel 2\n- regel 3\n\nAlles werkt en is opgeslagen.",
            "Klaar! De app staat open.",
            "Klaar.\n```\nwil je dit?\n```",
            "Alles is gefixt.",
            "Klaar.",
            "",
        ] {
            assert!(!asks_user(no), "{no}");
        }
    }
}
