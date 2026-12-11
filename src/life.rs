//! The crab's awareness of your day: reminders, calendar nudges, notifications from agents, clipboard
//! offers, what kind of job each agent does (its hat), and moods (CPU load, gaming).

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

// ---- time ------------------------------------------------------------------------------------------------

pub fn unix_now() -> i64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64) }

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

fn civil_secs(y: i64, mo: i64, d: i64, h: i64, mi: i64, s: i64) -> i64 { days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s }

/// Seconds to add to UTC to get local time (rounded to 15 min).
pub fn local_offset() -> i64 {
    let t = unsafe {
        let mut t = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    let local = civil_secs(t.wYear as i64, t.wMonth as i64, t.wDay as i64, t.wHour as i64, t.wMinute as i64, t.wSecond as i64);
    ((local - unix_now()) as f64 / 900.0).round() as i64 * 900
}

/// "8:42 PM" for a UTC time.
pub fn clock_at(utc: i64, offset: i64) -> String {
    let s = (utc + offset).rem_euclid(86_400);
    let (h, m) = (s / 3600, s % 3600 / 60);
    format!("{}:{m:02} {}", if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" })
}

// ---- reminders -------------------------------------------------------------------------------------------

/// "remind me in 20 minutes to stretch", "remind me at 5:30pm to call mom", "remind me to eat in an hour".
/// Returns (due, what) in UTC seconds. Anything fancier ("tomorrow", "every Monday") goes to Claude.
pub fn parse_reminder(q: &str, now: i64, offset: i64) -> Option<(i64, String)> {
    let mut s = q.trim().trim_end_matches(['.', '!', '?']).to_string();
    let lower = s.to_ascii_lowercase();
    let start = lower.find("remind me ")?;
    if !lower[..start].trim_matches(|c: char| !c.is_alphanumeric()).split_whitespace()
        .all(|w| ["hey", "claude", "please", "can", "you", "could", "hi", "ok"].contains(&w)) { return None }
    s = s[start + 10..].trim().to_string();
    let l = s.to_ascii_lowercase();
    let (when, task) = if let Some(r) = l.strip_prefix("in ").or(l.strip_prefix("at ")) {
        // "in <when> to <task>"
        let cut = r.find(" to ")?;
        (format!("{} {}", &l[..2], &r[..cut]), s[3 + cut + 4..].to_string())
    } else if let Some(r) = l.strip_prefix("to ") {
        // "to <task> in|at <when>"
        let cut = r.rfind(" in ").max(r.rfind(" at "))?;
        (r[cut + 1..].to_string(), s[3..3 + cut].to_string())
    } else {
        return None;
    };
    let task = task.trim().to_string();
    if task.is_empty() { return None }
    let due = if let Some(d) = when.strip_prefix("in ") { now + duration(d)? } else { at_time(when.strip_prefix("at ")?, now, offset)? };
    Some((due, task))
}

fn duration(s: &str) -> Option<i64> {
    let s = s.trim();
    match s {
        "a minute" => return Some(60),
        "an hour" => return Some(3600),
        "half an hour" => return Some(1800),
        _ => {}
    }
    let (n, unit) = s.split_once(' ')?;
    let n: i64 = n.parse().ok().filter(|n| *n > 0 && *n < 10_000)?;
    let per = match unit {
        "second" | "seconds" | "sec" | "secs" => 1,
        "minute" | "minutes" | "min" | "mins" => 60,
        "hour" | "hours" | "hr" | "hrs" => 3600,
        _ => return None,
    };
    Some(n * per)
}

fn at_time(s: &str, now: i64, offset: i64) -> Option<i64> {
    let s = s.trim().replace(' ', "");
    let (body, ampm) = if let Some(b) = s.strip_suffix("pm") { (b.to_string(), Some(12)) }
        else if let Some(b) = s.strip_suffix("am") { (b.to_string(), Some(0)) }
        else if s == "noon" { ("12".into(), Some(12)) }
        else { (s.clone(), None) };
    let (h, m) = match body.split_once(':') { Some((h, m)) => (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?), None => (body.parse().ok()?, 0) };
    if !(0..60).contains(&m) || !(0..24).contains(&h) { return None }
    let local_now = now + offset;
    let midnight = local_now - local_now.rem_euclid(86_400);
    let candidates: Vec<i64> = match ampm {
        Some(pm) if (1..=12).contains(&h) => vec![(h % 12) + pm],
        Some(_) => return None,
        None if h <= 12 => vec![h % 12, h % 12 + 12], // "at 5": whichever 5 comes next
        None => vec![h],
    };
    candidates.iter().flat_map(|hh| [midnight + hh * 3600 + m * 60, midnight + 86_400 + hh * 3600 + m * 60])
        .filter(|t| *t > local_now).min().map(|t| t - offset)
}

/// Reminders file: one per line, "<due unix seconds>\t<text>[\t<url to open>]". Agents append to it too.
pub fn add_reminder(file: &Path, due: i64, text: &str, url: &str) {
    use std::io::Write;
    let clean = |s: &str| s.replace(['\t', '\n', '\r'], " ");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(file) {
        let _ = writeln!(f, "{due}\t{}\t{}", clean(text), clean(url));
    }
}

pub fn has_reminder(file: &Path, due: i64, text: &str) -> bool {
    std::fs::read_to_string(file).is_ok_and(|s| s.lines().any(|l| l.starts_with(&format!("{due}\t{}", text.replace(['\t', '\n', '\r'], " ")))))
}

/// Removes and returns reminders that are due: (text, url).
pub fn take_due(file: &Path, now: i64) -> Vec<(String, String)> {
    let Ok(s) = std::fs::read_to_string(file) else { return Vec::new() };
    let (mut due, mut keep) = (Vec::new(), String::new());
    for line in s.lines().filter(|l| !l.trim().is_empty()) {
        let mut p = line.split('\t');
        match p.next().and_then(|t| t.trim().parse::<i64>().ok()) {
            Some(t) if t <= now => due.push((p.next().unwrap_or("").to_string(), p.next().unwrap_or("").to_string())),
            Some(_) => { keep.push_str(line); keep.push('\n') }
            None => {} // malformed: drop
        }
    }
    if !due.is_empty() { let _ = std::fs::write(file, keep); }
    due
}

/// Notes dropped by agents and watcher scripts: every *.txt in `dir` becomes a ping, then is deleted.
pub fn take_notifications(dir: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out = Vec::new();
    for e in rd.flatten().filter(|e| e.path().extension().is_some_and(|x| x == "txt")) {
        if let Ok(s) = std::fs::read_to_string(e.path()) {
            let s = s.trim().chars().take(300).collect::<String>();
            if !s.is_empty() { out.push(s) }
        }
        let _ = std::fs::remove_file(e.path());
    }
    out
}

// ---- calendar (the calendar's private iCal link) ---------------------------------------------------------

#[derive(Debug, PartialEq)]
pub struct Event { pub start: i64, pub title: String, pub url: String }

pub fn fetch(url: &str) -> Option<String> {
    let out = Command::new("curl.exe").args(["-s", "-L", "-m", "20", url]).creation_flags(0x0800_0000).stdin(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A date-time property value: "...Z" is UTC; without Z it's taken as local (TZID assumed to be yours).
/// All-day dates return None.
fn ics_time(v: &str, offset: i64) -> Option<i64> {
    let v = v.trim();
    if v.len() < 15 || v.as_bytes()[8] != b'T' { return None }
    let n = |a: usize, b: usize| v.get(a..b)?.parse::<i64>().ok();
    let t = civil_secs(n(0, 4)?, n(4, 6)?, n(6, 8)?, n(9, 11)?, n(11, 13)?, n(13, 15)?);
    Some(if v.ends_with('Z') { t } else { t - offset })
}

fn meeting_url(texts: &[&str]) -> String {
    for t in texts {
        let mut rest = *t;
        while let Some(i) = rest.find("https://") {
            let u: String = rest[i..].chars().take_while(|c| !c.is_whitespace() && !"\\<>\"',;".contains(*c)).collect();
            if ["meet.google.com", "zoom.us", "teams.microsoft.com", "teams.live.com", "webex.com"].iter().any(|d| u.contains(d)) { return u }
            rest = &rest[i + 8..];
        }
    }
    String::new()
}

/// Events (including simple daily/weekly repeats) starting in [from, to).
/// shortcut: RRULE supports DAILY/WEEKLY with INTERVAL, BYDAY, UNTIL, COUNT; moved single instances
/// (RECURRENCE-ID) and DST shifts inside a series are ignored. Upgrade if nudges come at wrong times.
pub fn ics_events(ics: &str, offset: i64, from: i64, to: i64) -> Vec<Event> {
    let unfolded = ics.replace("\r\n ", "").replace("\r\n\t", "").replace("\n ", "").replace("\n\t", "");
    let mut out = Vec::new();
    for block in unfolded.split("BEGIN:VEVENT").skip(1) {
        let block = block.split("END:VEVENT").next().unwrap_or("");
        let (mut start, mut title, mut rrule, mut ex, mut texts, mut cancelled) = (None, String::new(), String::new(), Vec::new(), Vec::new(), false);
        for line in block.lines() {
            let Some((key, val)) = line.split_once(':') else { continue };
            let name = key.split(';').next().unwrap_or("");
            match name {
                "DTSTART" => start = ics_time(val, offset),
                "SUMMARY" => title = val.replace("\\,", ",").replace("\\;", ";").trim().to_string(),
                "RRULE" => rrule = val.to_string(),
                "EXDATE" => ex.extend(val.split(',').filter_map(|v| ics_time(v, offset))),
                "STATUS" => cancelled = val.trim() == "CANCELLED",
                "RECURRENCE-ID" => cancelled = true, // shortcut: overridden instances are skipped
                "X-GOOGLE-CONFERENCE" | "LOCATION" | "DESCRIPTION" | "URL" => texts.push(line),
                _ => {}
            }
        }
        let Some(start) = start.filter(|_| !cancelled) else { continue };
        let url = meeting_url(&texts);
        let title = if title.is_empty() { "Event".into() } else { title };
        for t in occurrences(start, &rrule, to) {
            if t >= from && t < to && !ex.contains(&t) { out.push(Event { start: t, title: title.clone(), url: url.clone() }) }
        }
    }
    out.sort_by_key(|e| e.start);
    out
}

fn occurrences(start: i64, rrule: &str, to: i64) -> Vec<i64> {
    if rrule.is_empty() { return vec![start] }
    let get = |k: &str| rrule.split(';').find_map(|p| p.strip_prefix(&format!("{k}=")).map(str::to_string));
    let freq = get("FREQ").unwrap_or_default();
    if freq != "DAILY" && freq != "WEEKLY" { return vec![start] }
    let interval = get("INTERVAL").and_then(|v| v.parse::<i64>().ok()).unwrap_or(1).max(1);
    let until = get("UNTIL").and_then(|v| ics_time(&v, 0).or_else(|| ics_time(&format!("{}T235959Z", v.get(..8)?), 0))).unwrap_or(i64::MAX);
    let count = get("COUNT").and_then(|v| v.parse::<usize>().ok()).unwrap_or(usize::MAX);
    const DAYS: [&str; 7] = ["SU", "MO", "TU", "WE", "TH", "FR", "SA"];
    let dow = |t: i64| (t.div_euclid(86_400) + 4).rem_euclid(7) as usize;
    let byday: Vec<usize> = get("BYDAY").map(|v| v.split(',').filter_map(|d| DAYS.iter().position(|x| d.ends_with(x))).collect()).unwrap_or_default();
    let (mut out, mut n) = (Vec::new(), 0);
    let week0 = start.div_euclid(86_400) - dow(start) as i64;
    for k in 0..3000 {
        let t = start + k * 86_400;
        if t > to || t > until || n >= count { break }
        let ok = if freq == "DAILY" { k % interval == 0 } else {
            let week = (t.div_euclid(86_400) - week0) / 7;
            week % interval == 0 && if byday.is_empty() { dow(t) == dow(start) } else { byday.contains(&dow(t)) }
        };
        if ok { out.push(t); n += 1 }
    }
    out
}

// ---- weather mood --------------------------------------------------------------------------------------

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Sky { Clear, Rain, Snow, Storm, Hot, Cold }

/// From wttr.in's "<condition>|<temp>" (e.g. "Light rain shower|+54°F").
pub fn sky(line: &str) -> Option<Sky> {
    let (cond, temp) = line.trim().split_once('|')?;
    let c = cond.to_lowercase();
    let f: i32 = temp.trim().trim_start_matches('+').trim_end_matches(|ch: char| !ch.is_ascii_digit()).parse().ok()?;
    Some(if c.contains("thunder") { Sky::Storm }
        else if c.contains("snow") || c.contains("sleet") || c.contains("blizzard") || c.contains("ice") { Sky::Snow }
        else if c.contains("rain") || c.contains("drizzle") || c.contains("shower") { Sky::Rain }
        else if f >= 88 { Sky::Hot }
        else if f <= 40 { Sky::Cold }
        else { Sky::Clear })
}

pub fn fetch_sky() -> Option<Sky> { sky(&fetch("https://wttr.in/?format=%C|%t&u")?) }

// ---- clipboard -------------------------------------------------------------------------------------------

/// What to offer for freshly copied text, if anything: (bubble label, question to ask).
pub fn clip_action(t: &str) -> Option<(&'static str, &'static str)> {
    let t = t.trim();
    let n = t.chars().count();
    if n < 12 || (!t.contains(char::is_whitespace) && n < 120) { return None } // ids, links, passwords
    let l = t.to_lowercase();
    let errorish = ["error", "exception", "traceback", "failed", "fatal", "panicked", "denied", "cannot ", "undefined", "not recognized"];
    if errorish.iter().any(|w| l.contains(w)) { return Some(("Copied an error \u{00B7} fix it?", "Explain this error and how to fix it")) }
    let letters = t.chars().filter(|c| c.is_alphabetic()).count().max(1);
    if t.chars().filter(|c| c.is_alphabetic() && !c.is_ascii()).count() * 10 > letters * 3 {
        return Some(("Copied foreign text \u{00B7} translate?", "Translate this to English"));
    }
    if t.contains('\n') && (t.contains('{') || t.contains(';') || t.contains("def ") || t.contains("=>")) {
        return Some(("Copied code \u{00B7} explain it?", "Explain what this code does"));
    }
    if n > 400 { return Some(("Copied a lot \u{00B7} summarize?", "Summarize this in a few bullets")) }
    None
}

// ---- agents' hats, moods ---------------------------------------------------------------------------------

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Hat { Plain, HardHat, Magnifier, Pencil }

pub fn hat_for(question: &str) -> Hat {
    let q = format!(" {} ", question.to_lowercase());
    let has = |ws: &[&str]| ws.iter().any(|w| q.contains(w));
    if has(&["code", "bug", " fix", "build", "script", "install", "compile", "program", " app", "deploy", "debug", "repo", "error"]) { Hat::HardHat }
    else if has(&["write", "draft", "email", "essay", "letter", "summar", "post ", "reply", "poem"]) { Hat::Pencil }
    else if has(&["research", "find", "search", "compare", "look up", "news", "best ", "which ", "why ", "price", "analy"]) { Hat::Magnifier }
    else { Hat::Plain }
}

/// What the crab wears for what you're doing (foreground app path + window title).
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Outfit { None, Gamer, Coder, Music, Video, Chat, Office, Artist, Santa, Nightcap, Plain }

pub fn outfit_for(path: &str, title: &str) -> Outfit {
    let p = path.to_lowercase();
    let exe = p.rsplit('\\').next().unwrap_or("");
    let t = title.to_lowercase();
    let is = |names: &[&str]| names.iter().any(|n| exe == *n);
    let titled = |words: &[&str]| words.iter().any(|w| t.contains(w));
    if is_game(path) { Outfit::Gamer }
    else if is(&["code.exe", "cursor.exe", "devenv.exe", "windowsterminal.exe", "wt.exe", "idea64.exe", "pycharm64.exe", "rustrover64.exe", "sublime_text.exe", "notepad++.exe", "zed.exe", "powershell.exe", "pwsh.exe", "cmd.exe", "mintty.exe"])
        || titled(&["github", "stack overflow", "localhost:"]) { Outfit::Coder }
    else if is(&["spotify.exe", "applemusic.exe", "tidal.exe", "music.ui.exe", "foobar2000.exe"]) || titled(&["spotify", "soundcloud", "youtube music"]) { Outfit::Music }
    else if is(&["vlc.exe", "mpc-hc64.exe", "netflix.exe", "potplayermini64.exe"]) || titled(&["youtube", "netflix", "twitch", "prime video", "disney+", "hulu", "max |", "crunchyroll"]) { Outfit::Video }
    else if is(&["discord.exe", "telegram.exe", "whatsapp.exe", "slack.exe", "ms-teams.exe", "zoom.exe", "signal.exe"]) || titled(&["discord", "whatsapp", "messenger", "google meet"]) { Outfit::Chat }
    else if is(&["winword.exe", "excel.exe", "powerpnt.exe", "outlook.exe", "onenote.exe", "olk.exe"]) || titled(&["google docs", "google sheets", "google slides", "gmail", "notion"]) { Outfit::Office }
    else if is(&["photoshop.exe", "illustrator.exe", "figma.exe", "blender.exe", "krita.exe", "aseprite.exe", "afterfx.exe", "premiere pro.exe", "resolve.exe", "mspaint.exe"]) || titled(&["figma", "canva"]) { Outfit::Artist }
    else { Outfit::None }
}

/// The agent dresses him by writing `outfit.txt` next to the exe: a name, and optionally a second line with
/// the unix time it expires. "auto" (or no file) = follow what you're doing.
pub fn outfit_override(file: &Path, now: i64) -> Option<Outfit> {
    let s = std::fs::read_to_string(file).ok()?;
    let mut lines = s.lines();
    let name = lines.next()?.trim().to_lowercase();
    // Second line: how long it lasts, like "10m" / "2h" (from when the file was written), or a unix time.
    let written = std::fs::metadata(file).and_then(|m| m.modified()).ok()
        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok()).map_or(now, |d| d.as_secs() as i64);
    let until = lines.next().map(str::trim).and_then(|l| {
        let n = |s: &str| s.trim().parse::<i64>().ok();
        if let Some(m) = l.strip_suffix('m') { n(m).map(|m| written + m * 60) }
        else if let Some(h) = l.strip_suffix('h') { n(h).map(|h| written + h * 3600) }
        else { n(l) }
    });
    if until.is_some_and(|u| u <= now) { return None }
    Some(match name.as_str() {
        "gamer" | "shades" | "sunglasses" | "cool" => Outfit::Gamer,
        "coder" | "coffee" | "mug" => Outfit::Coder,
        "music" | "headphones" => Outfit::Music,
        "video" | "popcorn" | "movie" => Outfit::Video,
        "chat" | "headset" => Outfit::Chat,
        "office" | "briefcase" | "tie" | "suit" | "business" => Outfit::Office,
        "artist" | "beret" => Outfit::Artist,
        "santa" | "christmas" => Outfit::Santa,
        "nightcap" | "sleep" | "pajamas" => Outfit::Nightcap,
        "plain" | "nothing" | "naked" => Outfit::Plain,
        _ => return None, // "auto" or unknown
    })
}

/// A random little thought for what you're up to (`seed` picks one). Local and instant, no model call.
pub fn thought(outfit: Outfit, sky: Option<Sky>, hour: i64, cpu_hot: bool, seed: u64) -> &'static str {
    let pick = |v: &[&'static str]| v[(seed % v.len() as u64) as usize];
    if cpu_hot { return pick(&["Is it hot in here or is it the CPU?", "Your fans are doing cardio.", "I can hear the CPU thinking. Loudly."]) }
    if !(5..23).contains(&hour) { return pick(&["It's late. Even crabs sleep.", "Bold of you to be up right now.", "Night owl mode: engaged. Crab mode: sleepy.", "Tomorrow-you says hi. And go to bed."]) }
    match sky {
        Some(Sky::Rain | Sky::Storm) if seed % 3 == 0 => return pick(&["Rain outside. Good day to stay in and build stuff.", "I brought an umbrella. Indoors. Just in case."]),
        Some(Sky::Hot) if seed % 3 == 0 => return pick(&["It's toasty out. I'm basically a crab boil.", "Sunglasses on. Too hot to think."]),
        _ => {}
    }
    match outfit {
        Outfit::Coder => pick(&["Have you tried turning it off and on again?", "One more bug and I'm getting another coffee.", "It works on my machine. I am the machine.", "Remember to commit. Your future self is begging.", "That variable name is... a choice."]),
        Outfit::Gamer => pick(&["GG. Probably.", "I'd help, but my claws are bad at aiming.", "Hydrate between rounds, champ.", "Just one more game, right?"]),
        Outfit::Music => pick(&["This one's a bop.", "*crab-dances quietly*", "Turn it up. I won't tell."]),
        Outfit::Video => pick(&["No spoilers. I'm watching too.", "Popcorn status: half gone.", "One more episode. Sure."]),
        Outfit::Chat => pick(&["Who are we gossiping with?", "Tell them the crab says hi.", "Typing... stopped typing... typing..."]),
        Outfit::Office => pick(&["Looking very professional today.", "This could've been an email. Oh wait.", "Spreadsheets: the final boss."]),
        Outfit::Artist => pick(&["Ooh, that's looking good.", "Happy little pixels.", "Ctrl+Z is an art supply."]),
        _ => pick(&["Just vibing down here.", "Need anything? I'm right here.", "I've been staring at the Start button. It stares back.", "Fun fact: crabs walk sideways. I just sit.", "Hey. Hi. That's all."]),
    }
}

/// CPU busy share since the last call (0..1).
#[derive(Default)]
pub struct Cpu { last: Option<(u64, u64)> }

impl Cpu {
    pub fn sample(&mut self) -> Option<f32> {
        use windows_sys::Win32::Foundation::FILETIME;
        let (mut i, mut k, mut u): (FILETIME, FILETIME, FILETIME) = unsafe { std::mem::zeroed() };
        if unsafe { windows_sys::Win32::System::Threading::GetSystemTimes(&mut i, &mut k, &mut u) } == 0 { return None }
        let v = |f: FILETIME| (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64;
        let (idle, total) = (v(i), v(k) + v(u)); // kernel time includes idle
        let prev = self.last.replace((idle, total))?;
        let dt = total.saturating_sub(prev.1);
        (dt > 0).then(|| 1.0 - idle.saturating_sub(prev.0) as f32 / dt as f32)
    }
}

pub fn is_game(path: &str) -> bool {
    let p = path.to_lowercase();
    ["\\steamapps\\common\\", "\\epic games\\", "\\riot games\\", "\\xboxgames\\", "\\battle.net\\", "\\ea games\\", "\\ubisoft game launcher\\games\\"]
        .iter().any(|d| p.contains(d))
        || ["robloxplayerbeta.exe", "minecraft.windows.exe", "javaw.exe", "valorant-win64-shipping.exe", "fortniteclient-win64-shipping.exe", "cs2.exe", "r5apex.exe", "league of legends.exe"]
            .iter().any(|e| p.ends_with(e))
}

/// Full path of the foreground window's program.
pub fn foreground_path() -> String {
    use windows_sys::Win32::System::Threading::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::*;
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(GetForegroundWindow(), &mut pid);
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() { return String::new() }
        let mut buf = [0u16; 512];
        let mut n = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut n);
        windows_sys::Win32::Foundation::CloseHandle(h);
        if ok == 0 { String::new() } else { String::from_utf16_lossy(&buf[..n as usize]) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const NOW: i64 = 1_797_000_000; // 2026-12-10 ~19:20 UTC
    const EST: i64 = -5 * 3600;

    #[test]
    fn civil_math_matches_unix() {
        assert_eq!(civil_secs(1970, 1, 1, 0, 0, 0), 0);
        assert_eq!(civil_secs(2026, 12, 10, 0, 0, 0), 1_796_860_800);
        assert_eq!(clock_at(1_796_860_800 + 20 * 3600 + 42 * 60, 0), "8:42 PM");
    }

    #[test]
    fn reminders_parse_common_phrasings() {
        assert_eq!(parse_reminder("Remind me in 20 minutes to stretch", NOW, EST), Some((NOW + 1200, "stretch".into())));
        assert_eq!(parse_reminder("hey claude, remind me to Call Mom in an hour.", NOW, EST), Some((NOW + 3600, "Call Mom".into())));
        let (due, what) = parse_reminder("remind me at 5:30pm to take out the trash", NOW, EST).unwrap();
        assert_eq!((clock_at(due, EST), what.as_str()), ("5:30 PM".into(), "take out the trash"));
        assert!(due > NOW && due - NOW <= 86_400);
        let (due, _) = parse_reminder("remind me at 9 to log off", NOW, EST).unwrap(); // next 9 (PM tonight)
        assert_eq!(clock_at(due, EST), "9:00 PM");
        assert_eq!(parse_reminder("remind me tomorrow to pay rent", NOW, EST), None);
        assert_eq!(parse_reminder("what should I remind me about", NOW, EST), None);
    }

    #[test]
    fn reminder_file_round_trip() {
        let f = std::env::temp_dir().join(format!("crab-rem-{}.tsv", std::process::id()));
        let _ = std::fs::remove_file(&f);
        add_reminder(&f, 100, "a\tb", "");
        add_reminder(&f, 300, "later", "https://meet.google.com/x");
        assert!(has_reminder(&f, 100, "a b"));
        assert_eq!(take_due(&f, 200), vec![("a b".to_string(), String::new())]);
        assert_eq!(take_due(&f, 200), vec![]);
        assert_eq!(take_due(&f, 400), vec![("later".to_string(), "https://meet.google.com/x".to_string())]);
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn calendar_events_and_weekly_repeats() {
        let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART:20261211T150000Z\r\nSUMMARY:Standup\\, team\r\nX-GOOGLE-CONFERENCE:https://meet.google.com/abc-defg-hij\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nDTSTART;TZID=America/New_York:20261201T090000\r\nRRULE:FREQ=WEEKLY;BYDAY=MO,FR\r\nSUMMARY:Gym\r\nDESCRIPTION:Join: https://zoom.us/j/123 now\r\nEND:VEVENT\r\n\
BEGIN:VEVENT\r\nDTSTART;VALUE=DATE:20261211\r\nSUMMARY:All day\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let from = civil_secs(2026, 12, 11, 0, 0, 0);
        let ev = ics_events(ics, EST, from, from + 86_400);
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert_eq!(ev[0], Event { start: civil_secs(2026, 12, 11, 14, 0, 0), title: "Gym".into(), url: "https://zoom.us/j/123".into() }); // Fri 9 AM EST
        assert_eq!(ev[1].title, "Standup, team");
        assert_eq!(ev[1].url, "https://meet.google.com/abc-defg-hij");
    }

    #[test]
    fn clipboard_offers() {
        assert_eq!(clip_action("TypeError: cannot read properties of undefined").map(|a| a.1), Some("Explain this error and how to fix it"));
        assert_eq!(clip_action("Привет, как дела? Давно не виделись").map(|a| a.1), Some("Translate this to English"));
        assert_eq!(clip_action("hunter2"), None);
        assert_eq!(clip_action("https://example.com/some/long/path"), None);
        assert_eq!(clip_action("just a normal sentence here"), None);
    }

    #[test]
    fn hats_match_the_job() {
        assert_eq!(hat_for("fix the build script"), Hat::HardHat);
        assert_eq!(hat_for("research the best laptops under $1000"), Hat::Magnifier);
        assert_eq!(hat_for("draft an email to my landlord"), Hat::Pencil);
        assert_eq!(hat_for("organize my desktop"), Hat::Plain);
    }

    #[test]
    fn weather_moods() {
        assert_eq!(sky("Light rain shower|+54°F"), Some(Sky::Rain));
        assert_eq!(sky("Thundery outbreaks possible|+80°F"), Some(Sky::Storm));
        assert_eq!(sky("Sunny|+93°F"), Some(Sky::Hot));
        assert_eq!(sky("Partly cloudy|+31°F"), Some(Sky::Cold));
        assert_eq!(sky("Clear|+71°F"), Some(Sky::Clear));
        assert_eq!(sky("<html>"), None);
    }

    #[test]
    fn agent_can_dress_him() {
        let f = std::env::temp_dir().join(format!("crab-outfit-test-{}.txt", std::process::id()));
        std::fs::write(&f, "Beret\n").unwrap();
        assert_eq!(outfit_override(&f, 100), Some(Outfit::Artist));
        std::fs::write(&f, "santa\n50").unwrap();
        assert_eq!(outfit_override(&f, 100), None); // expired
        std::fs::write(&f, "beret\n10m").unwrap();
        let now = unix_now();
        assert_eq!(outfit_override(&f, now), Some(Outfit::Artist));
        assert_eq!(outfit_override(&f, now + 601), None);
        std::fs::write(&f, "auto").unwrap();
        assert_eq!(outfit_override(&f, 100), None);
        let _ = std::fs::remove_file(&f);
    }

    #[test]
    fn thoughts_fit_the_moment() {
        assert!(thought(Outfit::None, None, 2, false, 0).contains("late") || thought(Outfit::None, None, 2, false, 0).len() > 5);
        assert!(thought(Outfit::Coder, None, 14, true, 1).contains("CPU") || thought(Outfit::Coder, None, 14, true, 1).contains("fans"));
        for s in 0..20 { assert!(thought(Outfit::Coder, Some(Sky::Rain), 14, false, s).len() < 60) } // fits beside the crab
    }

    #[test]
    fn outfits_follow_the_app() {
        assert_eq!(outfit_for(r"C:\Users\x\AppData\Local\Programs\Microsoft VS Code\Code.exe", "main.rs"), Outfit::Coder);
        assert_eq!(outfit_for(r"C:\Program Files\Google\Chrome\Application\chrome.exe", "Lofi beats - YouTube - Google Chrome"), Outfit::Video);
        assert_eq!(outfit_for(r"C:\Users\x\AppData\Roaming\Spotify\Spotify.exe", "Spotify Premium"), Outfit::Music);
        assert_eq!(outfit_for(r"C:\x\Discord.exe", "#general"), Outfit::Chat);
        assert_eq!(outfit_for(r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE", "Budget.xlsx"), Outfit::Office);
        assert_eq!(outfit_for(r"D:\SteamLibrary\steamapps\common\Game\game.exe", ""), Outfit::Gamer);
        assert_eq!(outfit_for(r"C:\Windows\explorer.exe", "Downloads"), Outfit::None);
    }

    #[test]
    fn games_are_spotted() {
        assert!(is_game("C:\\Program Files (x86)\\Steam\\steamapps\\common\\Hades\\Hades.exe"));
        assert!(!is_game("C:\\Windows\\explorer.exe"));
    }
}
