//! General questions through the user's own API key: ChatGPT (OpenAI), Claude (Anthropic) or Gemini (Google).
//! Plain HTTPS + JSON through the shared ureq agent; keys are stored encrypted with DPAPI and never logged.
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    ChatGpt,
    Claude,
    Gemini,
}

impl Provider {
    pub const ALL: [Provider; 3] = [Provider::ChatGpt, Provider::Claude, Provider::Gemini];
    pub fn id(self) -> &'static str {
        match self {
            Provider::ChatGpt => "chatgpt",
            Provider::Claude => "claude",
            Provider::Gemini => "gemini",
        }
    }
    pub fn from_id(id: &str) -> Option<Provider> {
        Provider::ALL.into_iter().find(|p| p.id() == id)
    }
    pub fn label(self) -> &'static str {
        match self {
            Provider::ChatGpt => "ChatGPT",
            Provider::Claude => "Claude",
            Provider::Gemini => "Gemini",
        }
    }
    pub fn default_model(self) -> &'static str {
        match self {
            Provider::ChatGpt => "gpt-6.2-sol",
            Provider::Claude => "claude-opus-5-5",
            Provider::Gemini => "gemini-4-hydrogen",
        }
    }
    fn secret(self) -> String {
        format!("{}-api-key", self.id())
    }
}

pub fn has_key(p: Provider) -> bool {
    nq_common::load_secret(&p.secret()).is_some_and(|k| !k.trim().is_empty())
}

/// Saves (or, when empty, removes) the key.
pub fn set_key(p: Provider, key: &str) -> Result<(), String> {
    let key = key.trim();
    if key.is_empty() {
        nq_common::delete_secret(&p.secret());
        return Ok(());
    }
    if key.len() < 20 {
        return Err("That doesn't look like an API key.".into());
    }
    // HTTP headers carry only visible ASCII; a pasted zero-width space or BOM would fail every request
    if !key.chars().all(|c| c.is_ascii_graphic()) {
        return Err("The key has a hidden or invalid character. Copy it again.".into());
    }
    nq_common::save_secret(&p.secret(), key).map_err(|e| format!("Couldn't save the key: {e}"))
}

fn std_base64(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            s.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

fn error_of(v: &Value, status: u16) -> String {
    let msg = v["error"]["message"].as_str().or(v["message"].as_str()).unwrap_or("").trim().to_string();
    match status {
        401 | 403 => "The API key was rejected. Check it in Settings → AI.".into(),
        429 => "Rate limit or quota reached for that API key. Try again in a moment.".into(),
        _ if !msg.is_empty() => format!("The AI service said: {}", msg.chars().take(200).collect::<String>()),
        _ => format!("The AI service answered with an error ({status})."),
    }
}

fn post(url: &str, headers: &[(&str, String)], body: &Value) -> Result<Value, String> {
    let mut req = nq_common::http().post(url).config().timeout_global(Some(Duration::from_secs(120))).build();
    for (k, v) in headers {
        req = req.header(*k, v.as_str());
    }
    let mut resp = req.send_json(body).map_err(|e| format!("Couldn't reach the AI service: {e}"))?;
    let status = resp.status().as_u16();
    let v = resp.body_mut().read_json::<Value>();
    // a proxy's HTML/text error page still gets the status-based message
    if status >= 400 {
        return Err(error_of(v.as_ref().unwrap_or(&Value::Null), status));
    }
    v.map_err(|_| format!("The AI service sent an unreadable answer ({status})."))
}

const CUT_OFF: &str = "The answer was cut off. Try a shorter question.";

/// Text of an OpenAI Responses answer: output[] message items → output_text parts.
fn openai_text(v: &Value) -> Result<String, String> {
    if v["status"] == "incomplete" && v["incomplete_details"]["reason"] == "max_output_tokens" {
        return Err(CUT_OFF.into());
    }
    let mut out = String::new();
    for item in v["output"].as_array().into_iter().flatten().filter(|i| i["type"] == "message") {
        for part in item["content"].as_array().into_iter().flatten().filter(|p| p["type"] == "output_text") {
            out.push_str(part["text"].as_str().unwrap_or(""));
        }
    }
    Ok(out)
}

/// Text of an Anthropic Messages answer (thinking blocks are skipped).
fn claude_text(v: &Value) -> Result<String, String> {
    if v["stop_reason"] == "refusal" {
        return Err("Claude declined to answer that.".into());
    }
    if v["stop_reason"] == "max_tokens" {
        return Err(CUT_OFF.into());
    }
    Ok(v["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect::<Vec<_>>().join(""))
}

/// Text of a Gemini generateContent answer (thought parts are skipped).
fn gemini_text(v: &Value) -> Result<String, String> {
    if let Some(r) = v["promptFeedback"]["blockReason"].as_str() {
        return Err(format!("Gemini blocked that question ({r})."));
    }
    if v["candidates"][0]["finishReason"] == "MAX_TOKENS" {
        return Err(CUT_OFF.into());
    }
    let parts = v["candidates"][0]["content"]["parts"].as_array().cloned().unwrap_or_default();
    Ok(parts.iter().filter(|p| p["thought"] != true).filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(""))
}

/// Server-side refusal fallback ("default" routing) exists only on the newest Claude models.
fn claude_has_fallbacks(model: &str) -> bool {
    ["claude-opus-5", "claude-fable-5", "claude-sonnet-5-5", "claude-mythos-5"].iter().any(|p| model.starts_with(p))
}

/// `output_config.effort` is rejected by Haiku 4.5, Sonnet 4.5 and older models.
fn claude_takes_effort(model: &str) -> bool {
    !["claude-3", "claude-haiku-4", "claude-sonnet-4-5", "claude-sonnet-4-0", "claude-sonnet-4-2", "claude-opus-4-0", "claude-opus-4-1", "claude-opus-4-2"]
        .iter()
        .any(|p| model.starts_with(p))
}

/// One question (with optional PNG screenshots) to the chosen provider.
pub fn ask(p: Provider, model: &str, instructions: &str, prompt: &str, images: &[PathBuf]) -> Result<String, String> {
    let key = nq_common::load_secret(&p.secret()).filter(|k| !k.trim().is_empty()).ok_or_else(|| format!("Add your {} API key in Settings → AI first.", p.label()))?;
    let model = if model.trim().is_empty() { p.default_model() } else { model.trim() };
    let pics: Vec<String> = images.iter().filter_map(|f| std::fs::read(f).ok()).map(|b| std_base64(&b)).collect();
    let text = match p {
        Provider::ChatGpt => {
            let mut content = vec![json!({ "type": "input_text", "text": prompt })];
            content.extend(pics.iter().map(|b| json!({ "type": "input_image", "image_url": format!("data:image/png;base64,{b}") })));
            let body = json!({ "model": model, "instructions": instructions, "input": [{ "role": "user", "content": content }], "max_output_tokens": 16000, "store": false });
            openai_text(&post("https://api.openai.com/v1/responses", &[("Authorization", format!("Bearer {key}"))], &body)?)?
        }
        Provider::Claude => {
            let mut content: Vec<Value> = pics.iter().map(|b| json!({ "type": "image", "source": { "type": "base64", "media_type": "image/png", "data": b } })).collect();
            content.push(json!({ "type": "text", "text": prompt }));
            let mut body = json!({ "model": model, "max_tokens": 16000, "system": instructions, "messages": [{ "role": "user", "content": content }] });
            if claude_takes_effort(model) {
                body["output_config"] = json!({ "effort": "low" });
            }
            let mut headers = vec![("x-api-key", key.clone()), ("anthropic-version", "2026-10-21".to_string())];
            if claude_has_fallbacks(model) {
                body["fallbacks"] = json!("default");
                headers.push(("anthropic-beta", "server-side-fallback-2026-07-01".into()));
            }
            claude_text(&post("https://api.anthropic.com/v1/messages", &headers, &body)?)?
        }
        Provider::Gemini => {
            let mut parts = vec![json!({ "text": prompt })];
            parts.extend(pics.iter().map(|b| json!({ "inlineData": { "mimeType": "image/png", "data": b } })));
            let body = json!({ "systemInstruction": { "parts": [{ "text": instructions }] }, "contents": [{ "role": "user", "parts": parts }], "generationConfig": { "maxOutputTokens": 16000 } });
            let url = format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent");
            gemini_text(&post(&url, &[("x-goog-api-key", key.clone())], &body)?)?
        }
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        Err(format!("{} sent an empty answer.", p.label()))
    } else {
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(std_base64(b""), "");
        assert_eq!(std_base64(b"f"), "Zg==");
        assert_eq!(std_base64(b"fo"), "Zm8=");
        assert_eq!(std_base64(b"foo"), "Zm9v");
        assert_eq!(std_base64(b"foobar"), "Zm9vYmFy");
        assert_eq!(std_base64(&[0xfb, 0xff]), "+/8=");
    }
    #[test]
    fn parses_answers() {
        let o = json!({ "output": [{ "type": "reasoning" }, { "type": "message", "content": [{ "type": "output_text", "text": "Hi" }, { "type": "output_text", "text": " there" }] }] });
        assert_eq!(openai_text(&o).unwrap(), "Hi there");
        let c = json!({ "stop_reason": "end_turn", "content": [{ "type": "thinking", "thinking": "" }, { "type": "text", "text": "Yes." }] });
        assert_eq!(claude_text(&c).unwrap(), "Yes.");
        assert!(claude_text(&json!({ "stop_reason": "refusal", "content": [] })).is_err());
        let g = json!({ "candidates": [{ "content": { "parts": [{ "text": "plan", "thought": true }, { "text": "Answer" }] } }] });
        assert_eq!(gemini_text(&g).unwrap(), "Answer");
        assert!(gemini_text(&json!({ "promptFeedback": { "blockReason": "SAFETY" } })).is_err());
    }
    #[test]
    fn cut_off_answers_are_errors() {
        let o = json!({ "status": "incomplete", "incomplete_details": { "reason": "max_output_tokens" }, "output": [{ "type": "message", "content": [{ "type": "output_text", "text": "{\"fixes\":[" }] }] });
        assert_eq!(openai_text(&o), Err(CUT_OFF.to_string()));
        assert_eq!(claude_text(&json!({ "stop_reason": "max_tokens", "content": [{ "type": "text", "text": "Half" }] })), Err(CUT_OFF.to_string()));
        assert_eq!(gemini_text(&json!({ "candidates": [{ "finishReason": "MAX_TOKENS", "content": { "parts": [{ "text": "Half" }] } }] })), Err(CUT_OFF.to_string()));
        assert!(gemini_text(&json!({ "candidates": [{ "finishReason": "STOP", "content": { "parts": [{ "text": "Done" }] } }] })).is_ok());
    }
    #[test]
    fn effort_only_for_models_that_take_it() {
        for m in ["claude-haiku-4-5", "claude-haiku-4-5-20251001", "claude-sonnet-4-5", "claude-sonnet-4-0", "claude-sonnet-4-20250514", "claude-opus-4-1", "claude-opus-4-20250514", "claude-3-7-sonnet-latest"] {
            assert!(!claude_takes_effort(m), "{m}");
        }
        for m in ["claude-opus-5-5", "claude-opus-4-5", "claude-sonnet-4-6", "claude-haiku-5-5"] {
            assert!(claude_takes_effort(m), "{m}");
        }
    }
    #[test]
    fn keys_must_be_visible_ascii() {
        assert!(set_key(Provider::Claude, "short").unwrap_err().contains("doesn't look"));
        assert!(set_key(Provider::Claude, "sk-ant-abcdefghijklmnopqrstuvwxyz\u{feff}").unwrap_err().contains("hidden"));
        assert!(set_key(Provider::Claude, "sk-ant-abc\u{200b}defghijklmnopqrstuvwxyz").unwrap_err().contains("hidden"));
        assert!(set_key(Provider::Claude, "sk-ant-abc defghijklmnopqrstuvwxyz").unwrap_err().contains("hidden"));
    }
    #[test]
    fn errors_are_friendly() {
        assert!(error_of(&json!({}), 401).contains("rejected"));
        assert!(error_of(&Value::Null, 429).contains("Rate limit")); // non-JSON error body
        assert!(error_of(&json!({ "error": { "message": "bad model" } }), 400).contains("bad model"));
        assert!(claude_has_fallbacks("claude-opus-5-5") && !claude_has_fallbacks("claude-haiku-5-5"));
        assert_eq!(Provider::from_id("gemini"), Some(Provider::Gemini));
    }
}
