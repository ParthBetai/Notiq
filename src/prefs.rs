//! Preferences + small persistent counters, one JSON file: %APPDATA%\Notiq\state.json
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct Prefs {
    pub name: String,
    pub eye: String,
    pub body: String,
    pub palette: String,
    pub outfit: String,
    pub seasonal: bool,
    pub faces: bool,
    pub blink: bool,
    pub dance: bool,
    pub sleep: bool,
    pub sleep_min: u32,
    pub startup: bool,
    pub speed: String,
    pub confetti: bool,
    pub chimes: bool,
    pub notify: bool,
    pub warn_at: u32,
    pub pack: String,
    pub volume_hud: bool,
    pub battery_warn: bool,
    pub test_mode: bool,
    pub sound_volume: f32,
    pub focus_sec: u32,
    pub focus_end: u64,
    pub focus_len: u64,
    pub done_count: u32,
    pub badges: Vec<String>,
    pub helped: u32,
    pub dj: u32,
    pub focus_done: u32,
    pub limit_warned: String,
    /// "Welcome back, <name>" after unlocking; empty name = the Windows first name.
    pub greet: bool,
    pub user_name: String,
    /// Message popups per source.
    pub msg_whatsapp: bool,
    pub msg_instagram: bool,
    pub msg_email: bool,
    pub msg_chat: bool,
    /// Home screen: the quick apps in order (at most 5) and the weather/calendar/battery line.
    pub home_apps: Vec<String>,
    pub home_info: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            name: "Nova".into(),
            eye: "cyan".into(),
            body: "graphite".into(),
            palette: "classic".into(),
            outfit: "auto".into(),
            seasonal: true,
            faces: true,
            blink: true,
            dance: true,
            sleep: true,
            sleep_min: 10,
            startup: true,
            speed: "fast".into(),
            confetti: true,
            chimes: true,
            notify: true,
            warn_at: 80,
            pack: "classic".into(),
            volume_hud: true,
            battery_warn: true,
            test_mode: false,
            sound_volume: 0.5,
            focus_sec: 1500,
            focus_end: 0,
            focus_len: 0,
            done_count: 0,
            badges: vec![],
            helped: 0,
            dj: 0,
            focus_done: 0,
            limit_warned: String::new(),
            greet: true,
            user_name: String::new(),
            msg_whatsapp: true,
            msg_instagram: true,
            msg_email: true,
            msg_chat: false,
            home_apps: ["focus", "tray", "clips", "note", "chat"].map(String::from).to_vec(),
            home_info: true,
        }
    }
}

fn path() -> std::path::PathBuf {
    nq_common::data_dir().join("state.json")
}

impl Prefs {
    pub fn load() -> Prefs {
        let mut p: Prefs = nq_common::load_json(&path()).unwrap_or_default();
        if p.name == "Notiq" || p.name == "Robo" {
            p.name = "Nova".into(); // older builds named the mascot after the app
        }
        p
    }
    pub fn save(&self) {
        if let Err(e) = nq_common::save_json(&path(), self) {
            nq_common::log(&format!("prefs save failed: {e}"));
        }
    }
    /// "Reset everything": back to defaults but keep name, look and progress.
    pub fn reset(&mut self) {
        let keep = self.clone();
        *self = Prefs::default();
        self.name = keep.name;
        self.user_name = keep.user_name;
        self.eye = keep.eye;
        self.body = keep.body;
        self.done_count = keep.done_count;
        self.badges = keep.badges;
        self.helped = keep.helped;
        self.dj = keep.dj;
        self.focus_done = keep.focus_done;
    }
    /// (busy, done, error) traffic-light colours.
    pub fn lights(&self) -> (&'static str, &'static str, &'static str) {
        match self.palette.as_str() {
            "soft" => ("ffc27a", "8ef0a8", "ff8a8a"),
            "colorblind" => ("ffb000", "3d9bff", "ff5ac8"),
            _ => ("ff9a1f", "22e05a", "ff3b3b"),
        }
    }
    /// (peek, home-leave, view-leave, monitor-leave) ms and animation factor.
    pub fn timings(&self) -> (u64, u64, u64, u64, f32) {
        if self.speed == "normal" {
            (260, 400, 2200, 800, 0.8)
        } else {
            (140, 300, 1500, 600, 0.5)
        }
    }
    pub fn earn(&mut self, badge: &str) -> bool {
        if self.badges.iter().any(|b| b == badge) {
            return false;
        }
        self.badges.push(badge.into());
        true
    }
}

/// The 12 achievements: (id, icon, name, how).
pub const BADGES: [(&str, &str, &str, &str); 12] = [
    ("first", "🌱", "First task", "Claude Code finishes a task"),
    ("ten", "🔟", "Ten tasks", "10 tasks done"),
    ("fifty", "🏅", "Fifty tasks", "50 tasks done"),
    ("helper", "💬", "Helpful", "Answered 10 times from the island"),
    ("owl", "🦉", "Night owl", "A task done after midnight"),
    ("bird", "🐦", "Early bird", "A task done before 7 am"),
    ("marathon", "🏃", "Long haul", "A task of more than 15 minutes"),
    ("focus", "🎯", "Focus master", "5 focus blocks finished"),
    ("dj", "🎧", "DJ", "Controlled Spotify 10 times from the island"),
    ("tray", "📥", "Collector", "5 files in the tray"),
    ("mirror", "🪞", "On a roll", "Used the mirror"),
    ("gear", "👑", "Fully geared", "Tried every accessory"),
];

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reset_keeps_identity() {
        let mut p = Prefs { name: "Bob".into(), speed: "normal".into(), done_count: 7, ..Default::default() };
        p.reset();
        assert_eq!(p.name, "Bob");
        assert_eq!(p.speed, "fast");
        assert_eq!(p.done_count, 7);
    }
    #[test]
    fn badge_once() {
        let mut p = Prefs::default();
        assert!(p.earn("first"));
        assert!(!p.earn("first"));
    }
    #[test]
    fn old_files_load_with_defaults() {
        let p: Prefs = serde_json::from_str(r#"{"name":"X"}"#).unwrap();
        assert_eq!(p.name, "X");
        assert_eq!(p.sleep_min, 10);
    }
}
