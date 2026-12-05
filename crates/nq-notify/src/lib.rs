//! Message notifications (WhatsApp, Instagram, mail, ...) for the notch, taken from the toasts Windows
//! already received. An unpackaged exe can't use UserNotificationListener, so this reads Windows' own
//! notification database (wpndatabase.db) read-only, through the SQLite that ships with Windows
//! (winsqlite3.dll, loaded at runtime). Nothing is stored and message text is never logged.
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub id: i64,
    pub source: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub at_ms: u64,
}

type Sig = [Option<(u64, SystemTime)>; 2];

pub struct Watcher {
    db: PathBuf,
    wal: PathBuf,
    last_id: Option<i64>,
    sig: Option<Sig>,
    last_err: Option<String>,
}

impl Watcher {
    /// Watches `%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db`. Touches nothing.
    pub fn new() -> Watcher {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let local = local.unwrap_or_else(|| nq_common::home_dir().join("AppData").join("Local"));
        Watcher::with_path(local.join(r"Microsoft\Windows\Notifications\wpndatabase.db"))
    }

    pub fn with_path(db: PathBuf) -> Watcher {
        let mut wal = db.clone().into_os_string();
        wal.push("-wal");
        Watcher { db, wal: wal.into(), last_id: None, sig: None, last_err: None }
    }

    /// New toasts since the last poll, oldest first. The first successful call only records where we are.
    pub fn poll(&mut self) -> Result<Vec<Toast>, String> {
        let stat = |p: &Path| std::fs::metadata(p).ok().and_then(|m| Some((m.len(), m.modified().ok()?)));
        let sig = [stat(&self.wal), stat(&self.db)];
        if self.sig == Some(sig) {
            return Ok(Vec::new());
        }
        let res = self.read();
        match &res {
            Ok(_) => {
                // A write in the same clock tick as our stat can leave (len, mtime) unchanged: only trust settled files.
                let settled = sig.iter().flatten().all(|(_, t)| t.elapsed().is_ok_and(|e| e > Duration::from_secs(2)));
                self.sig = settled.then_some(sig);
                self.last_err = None;
            }
            Err(e) if self.last_err.as_ref() != Some(e) => {
                nq_common::log(&format!("nq-notify: {e}"));
                self.last_err = Some(e.clone());
            }
            Err(_) => {}
        }
        res
    }

    fn read(&mut self) -> Result<Vec<Toast>, String> {
        let db = Db::open(&self.db, SQLITE_OPEN_READONLY)?;
        // shortcut: if Windows ever recreates the database with smaller Ids, nothing shows until they pass last_id again.
        let Some(last) = self.last_id else {
            let mut max = 0;
            db.query("SELECT COALESCE(MAX(Id), 0) FROM Notification", None, |r| max = r.int(0))?;
            self.last_id = Some(max);
            return Ok(Vec::new());
        };
        let mut out = Vec::new();
        let sql = "SELECT n.Id, h.PrimaryId, n.Payload, n.ArrivalTime FROM Notification n \
                   LEFT JOIN NotificationHandler h ON h.RecordId = n.HandlerId \
                   WHERE n.Id > ?1 AND n.Type = 'toast' ORDER BY n.Id";
        db.query(sql, Some(last), |r| {
            let (aumid, xml) = (r.str(1), r.str(2));
            let (source, app) = classify(&aumid, &xml);
            let (title, body) = parse_toast(&xml);
            out.push(Toast { id: r.int(0), source, app, title, body, at_ms: filetime_ms(r.int(3)) });
        })?;
        if let Some(t) = out.last() {
            self.last_id = Some(t.id);
        }
        Ok(out)
    }
}

/// winsqlite3.dll loads and the notification database exists.
pub fn available() -> bool {
    api().is_ok() && Watcher::new().db.exists()
}

fn filetime_ms(ft: i64) -> u64 {
    const UNIX_EPOCH: i64 = 116_444_736_000_000_000; // 1970-01-01 in 100 ns ticks since 1601
    if ft > UNIX_EPOCH { ((ft - UNIX_EPOCH) / 10_000) as u64 } else { nq_common::now_ms() }
}

// ---------- classification ----------

const APPS: &[(&str, &str, &str)] = &[
    ("whatsapp", "whatsapp", "WhatsApp"),
    ("instagram", "instagram", "Instagram"),
    ("outlook", "email", "Outlook"),
    ("windowscommunicationsapps", "email", "Mail"),
    ("thunderbird", "email", "Thunderbird"),
    ("telegram", "telegram", "Telegram"),
    ("messenger", "messenger", "Messenger"),
    ("discord", "discord", "Discord"),
    ("slack", "slack", "Slack"),
    ("teams", "teams", "Teams"),
    ("mail", "email", "Mail"),
];
const SITES: &[(&str, &str, &str)] = &[
    ("web.whatsapp.com", "whatsapp", "WhatsApp"),
    ("instagram.com", "instagram", "Instagram"),
    ("mail.google.com", "email", "Gmail"),
    ("outlook.live.com", "email", "Outlook"),
    ("outlook.office.com", "email", "Outlook"),
    ("outlook.office365.com", "email", "Outlook"),
    ("web.telegram.org", "telegram", "Telegram"),
    ("messenger.com", "messenger", "Messenger"),
    ("discord.com", "discord", "Discord"),
    ("app.slack.com", "slack", "Slack"),
    ("teams.microsoft.com", "teams", "Teams"),
    ("teams.live.com", "teams", "Teams"),
];
const BROWSERS: &[(&str, &str)] =
    &[("msedge", "Edge"), ("chrome", "Chrome"), ("brave", "Brave"), ("firefox", "Firefox"), ("opera", "Opera"), ("vivaldi", "Vivaldi")];

/// `(source, app)` for a toast from app `aumid` with XML `payload`.
pub fn classify(aumid: &str, payload: &str) -> (String, String) {
    let a = aumid.to_ascii_lowercase();
    let pair = |s: &str, l: &str| (s.to_string(), l.to_string());
    if let Some((_, s, l)) = APPS.iter().find(|(k, ..)| a.contains(k)) {
        return pair(s, l);
    }
    if let Some((_, browser)) = BROWSERS.iter().find(|(k, _)| a.contains(k)) {
        // Browsers put the site in the attribution line; prefer it so message text can't spoof the source.
        let attribution: Vec<String> = texts(payload).into_iter().filter(|(at, _)| *at).map(|(_, t)| t).collect();
        let hay = if attribution.is_empty() { payload.to_ascii_lowercase() } else { attribution.join(" ").to_ascii_lowercase() };
        return SITES.iter().find(|(k, ..)| hay.contains(k)).map_or_else(|| pair("other", browser), |(_, s, l)| pair(s, l));
    }
    // "5319275A.Foo_8wekyb3d8bbwe!App" -> "Foo", "C:\x\foo.exe" -> "foo"
    let pkg = aumid.split('!').next().unwrap_or(aumid);
    let pkg = pkg.split('_').next().unwrap_or(pkg).trim_end_matches(".exe");
    let name = pkg.rsplit(['.', '\\', '/']).next().filter(|n| !n.is_empty()).unwrap_or(aumid);
    pair("other", name)
}

// ---------- toast XML ----------

/// `(title, body)`: the first `<text>` and the rest joined with " · " (attribution lines left out).
pub fn parse_toast(xml: &str) -> (String, String) {
    let all = texts(xml);
    let mut main = all.iter().filter(|(at, t)| !at && !t.trim().is_empty()).map(|(_, t)| t.as_str());
    let fallback = || all.iter().find(|(at, _)| *at).map(|(_, t)| t.clone()).or_else(|| attr(xml, "displayName"));
    let title = main.next().map(str::to_string).or_else(fallback).unwrap_or_default();
    let body = main.collect::<Vec<_>>().join(" · ");
    (clip(&title), clip(&body))
}

/// Decoded inner text of every `<text>` element in order, flagged `true` for `placement="attribution"`.
fn texts(xml: &str) -> Vec<(bool, String)> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<text") {
        rest = &rest[i + 5..];
        if !rest.starts_with(|c: char| c == '>' || c == '/' || c.is_whitespace()) {
            continue;
        }
        let Some(gt) = rest.find('>') else { break };
        let attrs = &rest[..gt];
        rest = &rest[gt + 1..];
        if attrs.ends_with('/') {
            continue;
        }
        let end = rest.find("</text>").unwrap_or(rest.len());
        out.push((attrs.contains("attribution"), decode(&rest[..end])));
        rest = &rest[end..];
    }
    out
}

fn attr(xml: &str, name: &str) -> Option<String> {
    let start = xml.find(&format!("{name}=\""))? + name.len() + 2;
    let len = xml[start..].find('"')?;
    Some(decode(&xml[start..start + len])).filter(|v| !v.trim().is_empty())
}

fn decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let ent = rest.find(';').map(|j| &rest[1..j]);
        let ch = ent.and_then(|e| match e {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => e
                .strip_prefix("#x")
                .or(e.strip_prefix("#X"))
                .map(|h| u32::from_str_radix(h, 16))
                .or(e.strip_prefix('#').map(str::parse))
                .and_then(Result::ok)
                .and_then(char::from_u32),
        });
        match (ch, ent) {
            (Some(c), Some(e)) => {
                out.push(c);
                rest = &rest[e.len() + 2..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// One line, at most 160 chars.
fn clip(s: &str) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= 160 { s } else { s.chars().take(159).chain(['…']).collect() }
}

// ---------- winsqlite3.dll ----------

const SQLITE_OPEN_READONLY: c_int = 0x1;
const SQLITE_ROW: c_int = 100;
const SQLITE_DONE: c_int = 101;
type H = *mut c_void;

// "system" is stdcall on x86 (how winsqlite3 exports) and the plain C ABI on x64.
struct Api {
    open_v2: unsafe extern "system" fn(*const c_char, *mut H, c_int, *const c_char) -> c_int,
    busy_timeout: unsafe extern "system" fn(H, c_int) -> c_int,
    prepare_v2: unsafe extern "system" fn(H, *const c_char, c_int, *mut H, *mut *const c_char) -> c_int,
    bind_int64: unsafe extern "system" fn(H, c_int, i64) -> c_int,
    step: unsafe extern "system" fn(H) -> c_int,
    column_int64: unsafe extern "system" fn(H, c_int) -> i64,
    column_blob: unsafe extern "system" fn(H, c_int) -> *const u8,
    column_bytes: unsafe extern "system" fn(H, c_int) -> c_int,
    finalize: unsafe extern "system" fn(H) -> c_int,
    close: unsafe extern "system" fn(H) -> c_int,
    errmsg: unsafe extern "system" fn(H) -> *const c_char,
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| unsafe { load() }).as_ref().map_err(String::clone)
}

unsafe fn load() -> Result<Api, String> {
    use windows::core::{w, PCSTR};
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    // System32 only, so a planted winsqlite3.dll next to the exe is never picked up.
    let m = LoadLibraryExW(w!("winsqlite3.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).map_err(|e| format!("winsqlite3.dll: {e}"))?;
    macro_rules! sym {
        ($n:literal) => {
            std::mem::transmute(GetProcAddress(m, PCSTR(concat!($n, "\0").as_ptr())).ok_or(concat!("winsqlite3.dll lacks ", $n))?)
        };
    }
    Ok(Api {
        open_v2: sym!("sqlite3_open_v2"),
        busy_timeout: sym!("sqlite3_busy_timeout"),
        prepare_v2: sym!("sqlite3_prepare_v2"),
        bind_int64: sym!("sqlite3_bind_int64"),
        step: sym!("sqlite3_step"),
        column_int64: sym!("sqlite3_column_int64"),
        column_blob: sym!("sqlite3_column_blob"),
        column_bytes: sym!("sqlite3_column_bytes"),
        finalize: sym!("sqlite3_finalize"),
        close: sym!("sqlite3_close"),
        errmsg: sym!("sqlite3_errmsg"),
    })
}

struct Db {
    a: &'static Api,
    h: H,
}

impl Db {
    fn open(path: &Path, flags: c_int) -> Result<Db, String> {
        let a = api()?;
        let p = path.to_str().and_then(|s| CString::new(s).ok()).ok_or("bad database path")?;
        let mut h = std::ptr::null_mut();
        let rc = unsafe { (a.open_v2)(p.as_ptr(), &mut h, flags, std::ptr::null()) };
        let db = Db { a, h }; // closed on drop, also when open failed
        if rc != 0 {
            return Err(db.err("open", rc));
        }
        unsafe { (a.busy_timeout)(h, 100) };
        Ok(db)
    }

    fn err(&self, what: &str, rc: c_int) -> String {
        let msg = unsafe { CStr::from_ptr((self.a.errmsg)(self.h)) }.to_string_lossy();
        format!("sqlite {what} failed ({rc}): {msg}")
    }

    /// Run one statement, binding `arg` to `?1`, calling `row` per result row.
    fn query(&self, sql: &str, arg: Option<i64>, mut row: impl FnMut(&Row)) -> Result<(), String> {
        let mut st = std::ptr::null_mut();
        let rc = unsafe { (self.a.prepare_v2)(self.h, sql.as_ptr().cast(), sql.len() as c_int, &mut st, std::ptr::null_mut()) };
        if rc != 0 {
            return Err(self.err("prepare", rc));
        }
        let r = Row { a: self.a, st }; // finalized on drop
        if let Some(v) = arg {
            unsafe { (self.a.bind_int64)(st, 1, v) };
        }
        loop {
            match unsafe { (self.a.step)(st) } {
                SQLITE_ROW => row(&r),
                SQLITE_DONE => return Ok(()),
                rc => return Err(self.err("step", rc)),
            }
        }
    }
}

impl Drop for Db {
    fn drop(&mut self) {
        unsafe { (self.a.close)(self.h) };
    }
}

struct Row {
    a: &'static Api,
    st: H,
}

impl Row {
    fn int(&self, i: c_int) -> i64 {
        unsafe { (self.a.column_int64)(self.st, i) }
    }

    /// A text or blob column as UTF-8; NULL gives "".
    fn str(&self, i: c_int) -> String {
        unsafe {
            let p = (self.a.column_blob)(self.st, i);
            let n = (self.a.column_bytes)(self.st, i);
            if p.is_null() || n <= 0 {
                return String::new();
            }
            String::from_utf8_lossy(std::slice::from_raw_parts(p, n as usize)).into_owned()
        }
    }
}

impl Drop for Row {
    fn drop(&mut self) {
        unsafe { (self.a.finalize)(self.st) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(a: &str, b: &str) -> (String, String) {
        (a.to_string(), b.to_string())
    }

    #[test]
    fn parses_toast_xml() {
        let xml = r#"<toast launch="x"><visual><binding template="ToastGeneric"><text>Tom &amp; Jerry</text>
            <text hint-maxLines="2">a &lt;b&gt; &quot;c&quot; &apos;d&apos; &#65;&#x42; &nbsp;</text><text/>
            <text>line
            two</text><text placement="attribution">web.whatsapp.com</text></binding></visual></toast>"#;
        assert_eq!(parse_toast(xml), s("Tom & Jerry", "a <b> \"c\" 'd' AB &nbsp; · line two"));
        assert_eq!(parse_toast(r#"<toast displayName="Ana"><visual><binding/></visual></toast>"#), s("Ana", ""));
        let long = parse_toast(&format!("<text>{}</text>", "x".repeat(300))).0;
        assert_eq!((long.chars().count(), long.ends_with('…')), (160, true));
    }

    #[test]
    fn classifies_sources() {
        let site = |host: &str, msg: &str| format!("<toast><text>Bo</text><text>{msg}</text><text placement=\"attribution\">{host}</text></toast>");
        let cases = [
            ("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App", String::new(), ("whatsapp", "WhatsApp")),
            ("Chrome", site("www.instagram.com", "hi"), ("instagram", "Instagram")),
            ("MSEdge", site("mail.google.com", "see instagram.com/x"), ("email", "Gmail")),
            ("Microsoft.OutlookForWindows_8wekyb3d8bbwe!Microsoft.OutlookforWindows", String::new(), ("email", "Outlook")),
            ("microsoft.windowscommunicationsapps_8wekyb3d8bbwe!microsoft.windowslive.mail", String::new(), ("email", "Mail")),
            ("MSTeams_8wekyb3d8bbwe!MSTeams", String::new(), ("teams", "Teams")),
            ("Chrome", site("example.com", "hi"), ("other", "Chrome")),
            ("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", String::new(), ("other", "WindowsTerminal")),
        ];
        for (aumid, payload, (src, app)) in cases {
            assert_eq!(classify(aumid, &payload), s(src, app), "{aumid}");
        }
    }

    #[test]
    fn watcher_end_to_end() {
        const SQLITE_OPEN_READWRITE_CREATE: c_int = 0x2 | 0x4;
        let dir = std::env::temp_dir().join(format!("nq-notify-test-{}-{}", std::process::id(), nq_common::now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("wpndatabase.db");
        let run = |sql: &str| Db::open(&path, SQLITE_OPEN_READWRITE_CREATE).unwrap().query(sql, None, |_| ()).unwrap();
        run("CREATE TABLE NotificationHandler (RecordId INTEGER PRIMARY KEY, PrimaryId TEXT)");
        run(r#"CREATE TABLE Notification ("Order" INTEGER PRIMARY KEY, Id INTEGER UNIQUE, HandlerId INTEGER, Type TEXT,
               Payload BLOB, Tag TEXT, "Group" TEXT, ExpiryTime INTEGER, ArrivalTime INTEGER, PayloadType TEXT)"#);
        run("INSERT INTO NotificationHandler VALUES (1, '5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App')");
        let insert = |id: i64, ty: &str, msg: &str| {
            run(&format!(
                "INSERT INTO Notification (Id, HandlerId, Type, Payload, ArrivalTime, PayloadType) VALUES ({id}, 1, '{ty}', \
                 CAST('<toast><visual><binding template=\"ToastGeneric\"><text>Ana</text><text>{msg}</text></binding></visual></toast>' AS BLOB), \
                 133000000000000000, 'xml')"
            ))
        };
        insert(5, "toast", "old");

        let mut w = Watcher::with_path(path.clone());
        assert_eq!(w.poll().unwrap(), vec![]);
        insert(6, "toast", "hi");
        insert(7, "badge", "3");
        let want = Toast { id: 6, source: "whatsapp".into(), app: "WhatsApp".into(), title: "Ana".into(), body: "hi".into(), at_ms: 1_655_526_400_000 };
        assert_eq!(w.poll().unwrap(), vec![want]);
        assert_eq!(w.poll().unwrap(), vec![]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Read-only look at this machine's real database: prints schema, counts and AUMIDs, never message text.
    /// `cargo test -p nq-notify -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn probe_real_db() {
        let mut w = Watcher::new();
        println!("available={} db={} wal_exists={}", available(), w.db.exists(), w.wal.exists());
        let db = Db::open(&w.db, SQLITE_OPEN_READONLY).expect("open");
        let p = |sql: &str, f: &mut dyn FnMut(&Row)| db.query(sql, None, f).unwrap();
        p("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND name LIKE 'Notification%'", &mut |r| println!("{}: {}", r.str(0), r.str(1)));
        p("SELECT Type, PayloadType, COUNT(*), MIN(Id), MAX(Id) FROM Notification GROUP BY 1, 2", &mut |r| {
            println!("type={} payload={} rows={} ids {}..{}", r.str(0), r.str(1), r.int(2), r.int(3), r.int(4))
        });
        p("SELECT COUNT(*), COUNT(DISTINCT Id), (SELECT COUNT(*) FROM NotificationHandler), MAX(ArrivalTime) FROM Notification", &mut |r| {
            let age = nq_common::now_ms().saturating_sub(filetime_ms(r.int(3))) / 60_000;
            println!("rows={} distinct_ids={} handlers={} newest_arrival={age} min ago", r.int(0), r.int(1), r.int(2))
        });
        p(
            "SELECT SUM(Payload LIKE '<%'), SUM(instr(Payload, 'attribution') > 0), SUM(instr(Payload, 'displayName') > 0), COUNT(*) \
             FROM Notification WHERE Type = 'toast'",
            &mut |r| println!("toasts: xml={} with_attribution={} with_displayName={} of {}", r.int(0), r.int(1), r.int(2), r.int(3)),
        );
        let mut per = std::collections::BTreeMap::<(String, String, String), i64>::new();
        p(
            "SELECT h.PrimaryId, n.Payload FROM Notification n LEFT JOIN NotificationHandler h ON h.RecordId = n.HandlerId WHERE n.Type = 'toast'",
            &mut |r| {
                let (src, app) = classify(&r.str(0), &r.str(1));
                *per.entry((r.str(0), src, app)).or_default() += 1;
            },
        );
        for ((aumid, src, app), n) in per {
            println!("{n:4} toasts  {aumid}  -> {src} / {app}");
        }
        let mut apps = std::collections::BTreeSet::new();
        p("SELECT PrimaryId FROM NotificationHandler", &mut |r| {
            let (src, app) = classify(&r.str(0), "");
            if src != "other" || BROWSERS.iter().any(|(_, b)| *b == app) {
                apps.insert(format!("{}  -> {src} / {app}", r.str(0)));
            }
        });
        println!("messaging/browser handlers: {apps:#?}");
        drop(db);
        println!("poll 1: {:?}", w.poll().map(|v| v.len()));
        println!("poll 2: {:?}", w.poll().map(|v| v.len()));
    }
}
