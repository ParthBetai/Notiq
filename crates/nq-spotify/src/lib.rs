//! Spotify: OAuth PKCE, Web API, cover art. Everything here blocks; call from worker threads.
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CLIENT_ID: &str = "4cd26d1c69a14dffa0649606f75a4418";
const REDIRECT: &str = "http://127.0.0.1:8888/callback";
const SCOPES: &str = "user-read-playback-state user-modify-playback-state";
const SECRET: &str = "spotify-token";
const API: &str = "https://api.spotify.com";

#[derive(Clone, Debug, Default, Serialize)]
pub struct Track { pub id: String, pub name: String, pub artist: String, pub image_url: String }
#[derive(Clone, Debug, Default, Serialize)]
pub struct SpotifyState {
    pub connected: bool, pub active: bool, pub is_playing: bool,
    pub progress_ms: u64, pub duration_ms: u64, pub track: Option<Track>, pub device: String,
}
#[derive(Clone, Debug, Serialize)]
pub struct Device { pub id: String, pub name: String, pub kind: String, pub active: bool, pub this_pc: bool, pub volume: Option<u32> }
pub struct Cover { pub width: u32, pub height: u32, pub rgba: Vec<u8>, pub color: (u8, u8, u8) }

#[derive(Serialize, Deserialize, Clone)]
struct Token { access_token: String, refresh_token: String, expires_at: u64 }

// ---------- pure helpers ----------

pub fn base64url(data: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() { s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char); }
    }
    s
}

fn random_bytes(n: usize) -> Result<Vec<u8>, String> {
    use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
    let mut b = vec![0u8; n];
    unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }
        .ok().map_err(|e| format!("Couldn't generate random bytes: {e}"))?;
    Ok(b)
}

fn sha256(data: &[u8]) -> Result<[u8; 32], String> {
    use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
    let mut out = [0u8; 32];
    unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, data, &mut out) }
        .ok().map_err(|e| format!("Couldn't compute the SHA-256 hash: {e}"))?;
    Ok(out)
}

pub fn pkce_challenge(verifier: &str) -> Result<String, String> { Ok(base64url(&sha256(verifier.as_bytes())?)) }

/// True when the token must be refreshed (60 s skew).
fn expiring(t: &Token, now: u64) -> bool { now + 60_000 >= t.expires_at }

fn urlencode(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => o.push(b as char),
            _ => o.push_str(&format!("%{b:02X}")),
        }
    }
    o
}

fn urldecode(s: &str) -> String {
    let b = s.as_bytes();
    let (mut o, mut i) = (Vec::new(), 0);
    while i < b.len() {
        match b[i] {
            b'+' => o.push(b' '),
            b'%' => match s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(v) => { o.push(v); i += 2 }
                None => o.push(b'%'),
            },
            c => o.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&o).into_owned()
}

fn form(pairs: &[(&str, &str)]) -> String {
    pairs.iter().map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v))).collect::<Vec<_>>().join("&")
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').filter_map(|p| p.split_once('=')).find(|(k, _)| *k == key).map(|(_, v)| urldecode(v))
}

// ---------- token handling ----------

static REFRESH_LOCK: Mutex<()> = Mutex::new(());
static RATE_LIMITED_UNTIL: AtomicU64 = AtomicU64::new(0);

fn load_token() -> Option<Token> {
    serde_json::from_str::<Token>(&nq_common::load_secret(SECRET)?).ok().filter(|t| !t.refresh_token.is_empty())
}
fn save_token(t: &Token) -> Result<(), String> {
    nq_common::save_secret(SECRET, &serde_json::to_string(t).unwrap())
        .map_err(|e| format!("Couldn't store the Spotify token securely: {e}"))
}

fn read_json(resp: &mut ureq::http::Response<ureq::Body>) -> Value {
    resp.body_mut().read_to_string().ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null)
}

/// Err = (spotify error code, message)
fn token_request(body: String, fallback: &str) -> Result<Value, (String, String)> {
    let mut r = nq_common::http().post("https://accounts.spotify.com/api/token")
        .content_type("application/x-www-form-urlencoded").send(body)
        .map_err(|e| (String::new(), format!("{fallback} ({e})")))?;
    let ok = r.status().is_success();
    let j = read_json(&mut r);
    if ok { return Ok(j); }
    let code = j["error"].as_str().unwrap_or("").to_string();
    let msg = j["error_description"].as_str().or(j["error"].as_str()).unwrap_or(fallback).to_string();
    Err((code, msg))
}

fn to_token(j: &Value, old_refresh: &str) -> Result<Token, String> {
    let access = j["access_token"].as_str().ok_or("Spotify returned no access token.")?.to_string();
    let refresh = j["refresh_token"].as_str().unwrap_or(old_refresh).to_string();
    let secs = j["expires_in"].as_u64().unwrap_or(3600);
    Ok(Token { access_token: access, refresh_token: refresh, expires_at: nq_common::now_ms() + secs * 1000 })
}

/// Returns a valid access token; refreshes (single-flight via lock) when expiring or `force`.
fn access_token(force: bool) -> Result<String, String> {
    let _g = REFRESH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let t = load_token().ok_or("Spotify isn't connected yet.")?;
    if !force && !expiring(&t, nq_common::now_ms()) { return Ok(t.access_token); }
    let body = form(&[("client_id", CLIENT_ID), ("grant_type", "refresh_token"), ("refresh_token", &t.refresh_token)]);
    match token_request(body, "Refreshing the Spotify token failed.") {
        Ok(j) => { let n = to_token(&j, &t.refresh_token)?; save_token(&n)?; Ok(n.access_token) }
        Err((code, msg)) => {
            if code == "invalid_grant" { nq_common::delete_secret(SECRET); }
            Err(msg)
        }
    }
}

// ---------- OAuth ----------

const DONE_PAGE: &str = "<!doctype html><html lang=\"en\"><body style=\"font-family:system-ui;background:#0b0e0b;color:white;padding:50px;text-align:center\"><h2>Spotify connected \u{2713}</h2><p>You can close this tab.</p></body></html>";

fn respond(s: &mut std::net::TcpStream, status: &str, ctype: &str, body: &str) {
    let _ = write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
}

pub fn is_connected() -> bool { load_token().is_some() }

pub fn disconnect() { nq_common::delete_secret(SECRET); }

pub fn connect() -> Result<(), String> {
    if is_connected() { return Ok(()); }
    let verifier = base64url(&random_bytes(64)?);
    let challenge = pkce_challenge(&verifier)?;
    let state = base64url(&random_bytes(24)?);
    let listener = TcpListener::bind("127.0.0.1:8888")
        .map_err(|e| format!("Couldn't start the local Spotify callback server on port 8888: {e}"))?;
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    let url = format!(
        "https://accounts.spotify.com/authorize?{}",
        form(&[("client_id", CLIENT_ID), ("response_type", "code"), ("redirect_uri", REDIRECT), ("scope", SCOPES),
               ("code_challenge_method", "S256"), ("code_challenge", &challenge), ("state", &state)])
    );
    std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", &url]).spawn()
        .map_err(|e| format!("Couldn't open the browser: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        if Instant::now() > deadline { return Err("Spotify connection timed out.".into()); }
        let mut s = match listener.accept() {
            Ok((s, _)) => s,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => { std::thread::sleep(Duration::from_millis(100)); continue; }
            Err(e) => return Err(format!("Spotify callback server error: {e}")),
        };
        let _ = s.set_nonblocking(false);
        let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 8192];
        let n = s.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let target = req.lines().next().unwrap_or("").split(' ').nth(1).unwrap_or("");
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        if path != "/callback" { respond(&mut s, "404 Not Found", "text/plain", ""); continue; }
        let result = (|| {
            if query_param(query, "state").as_deref() != Some(&state) { return Err("Invalid Spotify callback.".to_string()); }
            if query_param(query, "error").is_some() { return Err("Spotify connection cancelled.".to_string()); }
            let code = query_param(query, "code").filter(|c| !c.is_empty()).ok_or("No Spotify code received.")?;
            let body = form(&[("client_id", CLIENT_ID), ("grant_type", "authorization_code"), ("code", &code),
                              ("redirect_uri", REDIRECT), ("code_verifier", &verifier)]);
            let j = token_request(body, "Connecting Spotify failed.").map_err(|e| e.1)?;
            save_token(&to_token(&j, "")?)
        })();
        match &result {
            Ok(()) => respond(&mut s, "200 OK", "text/html; charset=utf-8", DONE_PAGE),
            Err(_) => respond(&mut s, "400 Bad Request", "text/plain; charset=utf-8", "Spotify connection failed."),
        }
        return result;
    }
}

// ---------- Web API ----------

fn api(method: &str, route: &str, json_body: Option<&str>) -> Result<Value, String> {
    api_try(method, route, json_body, false)
}

fn api_try(method: &str, route: &str, json_body: Option<&str>, retried: bool) -> Result<Value, String> {
    const WAIT: &str = "Spotify asks us to wait a moment.";
    if nq_common::now_ms() < RATE_LIMITED_UNTIL.load(Ordering::Relaxed) { return Err(WAIT.into()); }
    let token = access_token(retried)?;
    let url = format!("{API}{route}");
    let auth = format!("Bearer {token}");
    let agent = nq_common::http();
    let res = match method {
        "GET" => agent.get(&url).header("Authorization", &auth).call(),
        "POST" => agent.post(&url).header("Authorization", &auth).send_empty(),
        _ => match json_body {
            Some(b) => agent.put(&url).header("Authorization", &auth).content_type("application/json").send(b),
            None => agent.put(&url).header("Authorization", &auth).send_empty(),
        },
    };
    let mut r = res.map_err(|e| format!("Couldn't reach Spotify: {e}"))?;
    let status = r.status().as_u16();
    if status == 401 && !retried { return api_try(method, route, json_body, true); }
    if status == 429 {
        let secs = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(2);
        RATE_LIMITED_UNTIL.store(nq_common::now_ms() + secs * 1000, Ordering::Relaxed);
        return Err(WAIT.into());
    }
    if status == 204 { return Ok(Value::Null); }
    let j = read_json(&mut r);
    if !(200..300).contains(&status) {
        return Err(j["error"]["message"].as_str().map(String::from).unwrap_or_else(|| format!("Spotify HTTP {status}")));
    }
    Ok(j)
}

fn first_image(item: &Value) -> String {
    [&item["album"]["images"], &item["images"], &item["show"]["images"]]
        .into_iter().find_map(|v| v.as_array().filter(|a| !a.is_empty()))
        .map(|a| pick_image(a)).unwrap_or_default()
}

/// Smallest image at least 200 px wide, else the largest available.
fn pick_image(imgs: &[Value]) -> String {
    let w = |i: &Value| i["width"].as_u64().unwrap_or(0);
    imgs.iter().filter(|i| w(i) >= 200).min_by_key(|i| w(i))
        .or_else(|| imgs.iter().max_by_key(|i| w(i)))
        .and_then(|i| i["url"].as_str()).unwrap_or("").to_string()
}

fn is_this_pc(kind: &str, name: &str) -> bool {
    let n = name.to_lowercase();
    let host = std::env::var("COMPUTERNAME").unwrap_or_default().to_lowercase();
    kind == "Computer" && ((!host.is_empty() && n == host) || n.starts_with("web player"))
}

pub fn parse_state(j: &Value) -> SpotifyState {
    let mut st = SpotifyState { connected: true, ..Default::default() };
    let item = &j["item"];
    if j.is_null() || item.is_null() { return st; }
    let artist = match item["artists"].as_array() {
        Some(a) if !a.is_empty() => a.iter().filter_map(|x| x["name"].as_str()).collect::<Vec<_>>().join(", "),
        _ => item["show"]["name"].as_str().unwrap_or("").to_string(),
    };
    st.active = true;
    st.is_playing = j["is_playing"].as_bool().unwrap_or(false);
    st.progress_ms = j["progress_ms"].as_u64().unwrap_or(0);
    st.duration_ms = item["duration_ms"].as_u64().unwrap_or(0);
    st.device = j["device"]["name"].as_str().unwrap_or("").to_string();
    st.track = Some(Track {
        id: item["id"].as_str().unwrap_or("").into(),
        name: item["name"].as_str().filter(|s| !s.is_empty()).unwrap_or("Spotify").into(),
        artist,
        image_url: first_image(item),
    });
    st
}

pub fn state() -> Result<SpotifyState, String> {
    if !is_connected() { return Ok(SpotifyState::default()); }
    Ok(parse_state(&api("GET", "/v1/me/player?additional_types=track,episode", None)?))
}

pub fn control(action: &str) -> Result<(), String> {
    let (m, r) = match action {
        "play" => ("PUT", "/v1/me/player/play"),
        "pause" => ("PUT", "/v1/me/player/pause"),
        "next" => ("POST", "/v1/me/player/next"),
        "previous" => ("POST", "/v1/me/player/previous"),
        "toggle" => return control(if state()?.is_playing { "pause" } else { "play" }),
        _ => return Err("Unknown Spotify action.".into()),
    };
    api(m, r, None).map(|_| ())
}

pub fn seek(ms: u64) -> Result<(), String> { api("PUT", &format!("/v1/me/player/seek?position_ms={ms}"), None).map(|_| ()) }

pub fn parse_devices(j: &Value) -> Vec<Device> {
    j["devices"].as_array().into_iter().flatten()
        .filter(|d| d["id"].as_str().is_some_and(|s| !s.is_empty()) && !d["is_restricted"].as_bool().unwrap_or(false))
        .map(|d| {
            let (name, kind) = (d["name"].as_str().unwrap_or("").to_string(), d["type"].as_str().unwrap_or("").to_string());
            Device {
                id: d["id"].as_str().unwrap().into(), this_pc: is_this_pc(&kind, &name), name, kind,
                active: d["is_active"].as_bool().unwrap_or(false), volume: d["volume_percent"].as_u64().map(|v| v as u32),
            }
        }).collect()
}

pub fn devices() -> Result<Vec<Device>, String> { Ok(parse_devices(&api("GET", "/v1/me/player/devices", None)?)) }

pub fn transfer(device_id: &str) -> Result<(), String> {
    if !(6..=80).contains(&device_id.len()) || !device_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        return Err("Unknown device.".into());
    }
    api("PUT", "/v1/me/player", Some(&json!({"device_ids": [device_id], "play": true}).to_string()))
        .map(|_| ())
        .map_err(|e| if e.to_lowercase().contains("premium") { "Switching devices requires Spotify Premium.".into() } else { e })
}

// ---------- cover art ----------

/// Album tint as in the original: saturation-weighted mean of a 12x12 downscale, brightened to max channel ~200.
pub fn album_color(rgba: &[u8], w: u32, h: u32) -> (u8, u8, u8) {
    const N: usize = 12;
    let (w, h) = (w as usize, h as usize);
    let (mut sum, mut cnt) = ([[0f64; 3]; N * N], [0f64; N * N]);
    for y in 0..h {
        for x in 0..w {
            let c = (y * N / h) * N + x * N / w;
            let p = &rgba[(y * w + x) * 4..];
            for k in 0..3 { sum[c][k] += p[k] as f64; }
            cnt[c] += 1.0;
        }
    }
    let (mut t, mut n) = ([0f64; 3], 0f64);
    for c in 0..N * N {
        if cnt[c] == 0.0 { continue; }
        let p = [sum[c][0] / cnt[c], sum[c][1] / cnt[c], sum[c][2] / cnt[c]];
        let sat = p.iter().cloned().fold(0., f64::max) - p.iter().cloned().fold(255., f64::min);
        let wt = 1.0 + sat / 16.0;
        for k in 0..3 { t[k] += p[k] * wt; }
        n += wt;
    }
    if n == 0.0 { return (30, 215, 96); }
    let boost = 200.0 / (t[0].max(t[1]).max(t[2]) / n).max(60.0);
    let f = |v: f64| (v / n * boost).round().min(255.0) as u8;
    (f(t[0]), f(t[1]), f(t[2]))
}

type CoverData = (u32, u32, Vec<u8>, (u8, u8, u8));
static COVERS: Mutex<Vec<(String, Arc<CoverData>)>> = Mutex::new(Vec::new());

pub fn cover(image_url: &str) -> Option<Cover> {
    if !image_url.starts_with("https://") { return None; }
    let hit = COVERS.lock().ok()?.iter().find(|(u, _)| u == image_url).map(|(_, c)| c.clone());
    let c = match hit {
        Some(c) => c,
        None => {
            let mut r = nq_common::http().get(image_url).call().ok()?;
            if !r.status().is_success() { return None; }
            let bytes = r.body_mut().with_config().limit(8_000_000).read_to_vec().ok()?;
            let mut dec = zune_jpeg::JpegDecoder::new(std::io::Cursor::new(&bytes));
            let rgb = dec.decode().ok()?;
            let info = dec.info()?;
            let (w, h) = (info.width as u32, info.height as u32);
            if rgb.len() != (w * h * 3) as usize { return None; }
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for p in rgb.chunks_exact(3) { rgba.extend_from_slice(&[p[0], p[1], p[2], 255]); }
            let color = album_color(&rgba, w, h);
            let c = Arc::new((w, h, rgba, color));
            let mut cache = COVERS.lock().ok()?;
            cache.push((image_url.to_string(), c.clone()));
            if cache.len() > 4 { cache.remove(0); }
            c
        }
    };
    Some(Cover { width: c.0, height: c.1, rgba: c.2.clone(), color: c.3 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_vectors() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn pkce_rfc7636_appendix_b() {
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(pkce_challenge(v).unwrap(), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }

    #[test]
    fn random_is_random() {
        assert_ne!(random_bytes(16).unwrap(), random_bytes(16).unwrap());
    }

    #[test]
    fn expiry() {
        let t = Token { access_token: "a".into(), refresh_token: "r".into(), expires_at: 100_000 };
        assert!(!expiring(&t, 39_999));
        assert!(expiring(&t, 40_000));
        assert!(expiring(&t, 200_000));
    }

    #[test]
    fn url_codec() {
        assert_eq!(urlencode("a b&c"), "a%20b%26c");
        assert_eq!(urldecode("a%20b+c%26"), "a b c&");
        assert_eq!(urldecode("100%"), "100%");
        assert_eq!(query_param("code=x%2By&state=s", "code").as_deref(), Some("x+y"));
    }

    #[test]
    fn parse_player_sample() {
        let j: Value = serde_json::from_str(r#"{"is_playing":true,"progress_ms":1234,
          "device":{"name":"Desk","type":"Computer"},
          "item":{"id":"t1","name":"Song","duration_ms":200000,
            "artists":[{"name":"A"},{"name":"B"}],
            "album":{"images":[{"url":"big","width":640},{"url":"mid","width":300},{"url":"small","width":64}]}}}"#).unwrap();
        let s = parse_state(&j);
        assert!(s.connected && s.active && s.is_playing);
        assert_eq!((s.progress_ms, s.duration_ms), (1234, 200000));
        let t = s.track.unwrap();
        assert_eq!((t.name.as_str(), t.artist.as_str(), t.image_url.as_str()), ("Song", "A, B", "mid"));
        assert_eq!(s.device, "Desk");
        assert!(!parse_state(&Value::Null).active);
    }

    #[test]
    fn parse_podcast_and_devices() {
        let j: Value = serde_json::from_str(r#"{"item":{"id":"e","name":"Ep","duration_ms":5,"show":{"name":"Show","images":[{"url":"u","width":64}]}}}"#).unwrap();
        let t = parse_state(&j).track.unwrap();
        assert_eq!((t.artist.as_str(), t.image_url.as_str()), ("Show", "u"));
        let d: Value = serde_json::from_str(r#"{"devices":[{"id":"abc","name":"Web Player (Edge)","type":"Computer","is_active":true,"volume_percent":40},
          {"id":null,"name":"x","type":"Speaker"},{"id":"r","name":"y","type":"Speaker","is_restricted":true}]}"#).unwrap();
        let v = parse_devices(&d);
        assert_eq!(v.len(), 1);
        assert!(v[0].this_pc && v[0].active && v[0].volume == Some(40));
    }

    #[test]
    fn color_extraction() {
        // solid (100,50,50): boost = 200/100 = 2
        let px: Vec<u8> = (0..24 * 24).flat_map(|_| [100, 50, 50, 255]).collect();
        assert_eq!(album_color(&px, 24, 24), (200, 100, 100));
        // dark image: max channel clamps to 60 before boost
        let px: Vec<u8> = (0..4).flat_map(|_| [10, 10, 10, 255]).collect();
        assert_eq!(album_color(&px, 2, 2), (33, 33, 33));
    }

    #[test]
    fn transfer_rejects_bad_id() {
        assert_eq!(transfer("a b").unwrap_err(), "Unknown device.");
    }
}
