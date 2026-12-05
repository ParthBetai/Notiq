use super::*;

fn ics() -> String {
    [
        "BEGIN:VCALENDAR",
        "BEGIN:VEVENT", "SUMMARY:Wiskunde\\, toets", "DTSTART:20261009T083000Z", "DTEND:20261009T093000Z", "END:VEVENT",
        "BEGIN:VEVENT", "SUMMARY:Voetbal", "DTSTART;TZID=Europe/Amsterdam:20261001T180000", "DTEND;TZID=Europe/Amsterdam:20261001T193000",
        "RRULE:FREQ=WEEKLY;UNTIL=20261231T000000Z", "END:VEVENT",
        "BEGIN:VEVENT", "SUMMARY:Verjaardag", "DTSTART;VALUE=DATE:20261012", "END:VEVENT",
        "BEGIN:VEVENT", "SUMMARY:Lange titel die", " doorloopt", "DTSTART:20261020T120000Z", "END:VEVENT",
        "END:VCALENDAR",
    ]
    .join("\r\n")
}
fn l(y: i64, mo: i64, d: i64, h: i64, mi: i64) -> u64 {
    local_ms(y, mo, d, h, mi, 0)
}
fn ev(extra: &str) -> IcsEvent {
    parse_ics(&format!("BEGIN:VEVENT\nSUMMARY:x\nDTSTART:20261001T090000\nDTEND:20261001T100000\n{extra}\nEND:VEVENT")).remove(0)
}

#[test]
fn ics_basic() {
    let e = parse_ics(&ics());
    assert_eq!(e.len(), 4);
    assert_eq!(e[0].title, "Wiskunde, toets");
    assert_eq!(e[0].start, utc_ms(2026, 10, 9, 8, 30, 0));
    assert_eq!(e[0].duration, 3_600_000);
    assert!(e[2].all_day);
    assert_eq!(e[3].title, "Lange titel diedoorloopt");
}

#[test]
fn ics_weekly_and_until() {
    let f = &parse_ics(&ics())[1];
    assert_eq!(next_start(f, l(2026, 10, 8, 12, 0)), Some(l(2026, 10, 8, 18, 0)));
    assert_eq!(next_start(f, l(2027, 1, 5, 0, 0)), None);
    assert_eq!(ics_date("nonsense"), None);
}

#[test]
fn ics_extra() {
    assert_eq!(ics_date("20261012"), Some(l(2026, 10, 12, 0, 0)));
    assert_eq!(ics_date("20261009T083000"), Some(l(2026, 10, 9, 8, 30)));
    let e = parse_ics("BEGIN:VEVENT\nDTSTART;VALUE=DATE-TIME:20261009T083000\nEND:VEVENT");
    assert!(!e[0].all_day);
    assert_eq!(parse_ics("BEGIN:VEVENT\nSUMMARY:a\\;b\\\\c\\nd\nDTSTART:20261009\nEND:VEVENT")[0].title, "a;b\\c d");
    let long = format!("BEGIN:VEVENT\nSUMMARY:{}\nDTSTART:20261009\nEND:VEVENT", "a".repeat(200));
    assert_eq!(parse_ics(&long)[0].title.len(), 120);
    assert!(parse_ics("BEGIN:VEVENT\nSUMMARY:a\nEND:VEVENT").is_empty());
    assert_eq!(next_start(&ev(""), l(2030, 1, 1, 0, 0)), Some(ev("").start));
    assert_eq!(next_start(&ev("RRULE:FREQ=MONTHLY"), l(2030, 1, 1, 0, 0)), Some(ev("").start));
    let d = ev("RRULE:FREQ=DAILY;INTERVAL=2");
    assert_eq!(next_start(&d, l(2026, 10, 4, 12, 0)), Some(l(2026, 10, 5, 9, 0)));
    assert_eq!(next_start(&d, l(2026, 10, 1, 9, 30)), Some(d.start));
}

#[test]
fn ics_next_and_label() {
    let now = l(2026, 10, 8, 12, 0);
    let n = parse_ics_next(&ics(), now).unwrap();
    assert_eq!(n.title, "Voetbal");
    assert_eq!(n.end_ms - n.start_ms, 5_400_000);
    assert_eq!(event_label(&n, now), "Voetbal · 18:00");
    let t = CalEvent { title: "Dentist".into(), start_ms: l(2026, 10, 9, 9, 0), end_ms: l(2026, 10, 9, 10, 0), all_day: false };
    assert_eq!(event_label(&t, now), "Tomorrow 09:00 · Dentist");
    let b = CalEvent { title: String::new(), start_ms: l(2026, 10, 8, 0, 0), end_ms: l(2026, 10, 9, 0, 0), all_day: true };
    assert_eq!(event_label(&b, now), "Appointment · today");
    assert_eq!(local_parts(l(2026, 10, 8, 18, 5)).3..=local_parts(l(2026, 10, 8, 18, 5)).4, 18..=5);
}

#[test]
fn when() {
    assert_eq!(when_text(true, 500, 0), "today");
    assert_eq!(when_text(false, 0, 0), "now");
    assert_eq!(when_text(false, 9, 0), "in 9 min");
    let s = l(2026, 10, 8, 14, 30);
    assert_eq!(when_text(false, 75, s), "14:30");
}

#[test]
fn tray() {
    let dir = std::env::temp_dir().join(format!("nq-extras-tray-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let files: Vec<String> = (0..25).map(|i| { let p = dir.join(format!("f{i}.txt")); std::fs::write(&p, "x").unwrap(); p.to_string_lossy().into_owned() }).collect();
    let mut t = Vec::new();
    tray_insert(&mut t, &files);
    assert_eq!(t.len(), 20);
    assert_eq!(t[0], files[19]);
    tray_insert(&mut t, &files[20..25]);
    assert_eq!(t.len(), 24);
    let mut t = vec![files[0].clone()];
    tray_insert(&mut t, &[files[1].clone(), files[2].clone(), "rel.txt".into(), "C:\\nope\\missing.txt".into(), files[0].clone()]);
    assert_eq!(t, vec![files[2].clone(), files[1].clone(), files[0].clone()]);
    assert_eq!(tray_open("C:\\definitely\\not\\in\\tray.txt"), Err("This file is not in the tray.".into()));
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn sizes() {
    let s: Vec<_> = [0, 500, 1499, 999_999, 1_000_000, 12_345_678].map(size_text).into();
    assert_eq!(s, ["", "1 kB", "1 kB", "1000 kB", "1.0 MB", "12 MB"]);
}

#[test]
fn clips() {
    let mut c = Clips::new();
    for t in ["a", "b", "a"] {
        c.push(t.into());
    }
    let v = |c: &Clips| c.items().iter().map(|x| x.text.clone()).collect::<Vec<_>>();
    assert_eq!(v(&c), ["a", "b"]);
    assert!(!c.push("   ".into()));
    assert!(!c.push("x".repeat(20_001)));
    assert!(!c.push("x".repeat(20_001)));
    assert_eq!(c.items().len(), 2);
    let mut c = Clips::new();
    for i in 0..9 {
        c.push(i.to_string());
    }
    assert_eq!(c.items().len(), 8);
    assert_eq!(c.items()[7].text, "1");
    let mut c = Clips::new();
    c.push("y".repeat(401));
    assert_eq!(c.items()[0].preview(), ("y".repeat(400), true));
    assert_eq!(c.copy(99), Err("Not found.".into()));
    c.push("z".into());
    assert_eq!(c.copy(1).unwrap().len(), 401);
    assert!(!c.push("y".repeat(401))); // equals lastClip
    assert_eq!(c.items()[0].text.len(), 401);
    c.clear();
    assert!(c.items().is_empty());
}

#[test]
fn kinds() {
    for t in ["#ff8800", "ff8800", "rgb(1,2,3)"] {
        assert_eq!(kind_of(t), "colour", "{t}");
    }
    assert_eq!(kind_of("a@b.co"), "mail");
    for t in ["https://x.com/a", "www.x.com", "example.com/path"] {
        assert_eq!(kind_of(t), "link", "{t}");
    }
    for t in ["npm install", "const a = 1;", "x => y", "$ ls", "<div>", "let x = 5", "foo {\n}"] {
        assert_eq!(kind_of(t), "code", "{t}");
    }
    for t in ["hello world", "let me know", "letter", "Hello there."] {
        assert_eq!(kind_of(t), "text", "{t}");
    }
}

#[test]
fn agos() {
    let n = 10_000_000;
    assert_eq!([ago(n - 30_000, n), ago(n - 300_000, n), ago(n - 125 * 60_000, n), ago(0, n)], ["now", "5 min", "2 h", ""]);
}

#[test]
fn notes() {
    use NoteLine::*;
    let c = |d, t: &str| Check { done: d, text: t.into() };
    assert_eq!(note_line("[ ] milk"), c(false, "milk"));
    assert_eq!(note_line("- [x] done"), c(true, "done"));
    assert_eq!(note_line("* [X] Done"), c(true, "Done"));
    assert_eq!(note_line("- item"), Bullet("item".into()));
    assert_eq!(note_line("• item"), Bullet("item".into()));
    assert_eq!(note_line("plain"), Plain("plain".into()));
    assert_eq!(note_line(""), Blank);
    assert_eq!(tick_line("- [ ] a [x]"), "- [x] a [x]");
    assert_eq!(tick_line("- [x] a"), "- [ ] a");
    assert_eq!(cap_note(&"a".repeat(25_000)).len(), 20_000);
}

#[test]
fn hud_and_battery() {
    assert_eq!(volume_hud(62, false), "🔊 ▮▮▮▮▮▮▯▯▯▯ 62%");
    assert_eq!(volume_hud(15, false), "🔈 ▮▮▯▯▯▯▯▯▯▯ 15%");
    assert!(volume_hud(20, false).starts_with("🔈 ▮▮▯"));
    assert!(volume_hud(21, false).starts_with("🔉 ▮▮▯"));
    assert_eq!(volume_hud(50, true), "🔇 Sound off");
    let mut w = BatteryWarn::default();
    assert_eq!(w.check(19, false), Some(19));
    assert_eq!(w.check(19, false), None);
    assert_eq!(w.check(9, false), Some(9));
    assert_eq!(w.check(9, false), None);
    assert_eq!(w.check(9, true), None);
    assert_eq!(w.check(19, false), Some(19));
    assert_eq!(parse_bt_lines("85|WH-1000XM4\r\nabc|X\n50|\n50\n"), [BtDevice { name: "WH-1000XM4".into(), percent: 85 }]);
}

#[test]
fn weather_icons_and_config() {
    let i: Vec<_> = [(0, true), (0, false), (2, true), (45, true), (61, true), (71, true), (80, true), (95, true)].map(|(c, d)| weather_icon(c, d)).into();
    assert_eq!(i, ["☀", "🌙", "⛅", "🌫", "🌧", "❄", "🌦", "⛈"]);
    assert_eq!(weather_text(61), "Rain");
    assert_eq!(normalize_calendar_url("webcal://x/y.ics").unwrap(), "https://x/y.ics");
    assert_eq!(normalize_calendar_url("http://x"), Err("Paste an https or webcal link to your calendar.".into()));
    assert_eq!(normalize_calendar_url("  ").unwrap(), "");
    assert_eq!(normalize_city(&format!("  {}", "a".repeat(100))).len(), 80);
    assert_eq!(normalize_city("  "), "");
    assert_eq!(url_encode("São Paulo"), "S%C3%A3o%20Paulo");
}
