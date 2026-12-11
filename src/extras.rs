//! Instant local answers (no model round trip), screen snapshots for "what's this?", proactive pings
//! (battery, finished downloads) and phone handoff (agent results to Telegram while you're away).

use std::collections::HashMap;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

const NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, PartialEq)]
pub enum Quick { Time, Date, Weather(String), VolumeUp, VolumeDown, Mute, Lock }

/// Lowercase, punctuation dropped, "hey claude"/"please" trimmed.
fn normalize(q: &str) -> String {
    let s: String = q.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '\'' { c } else { ' ' }).collect();
    let mut s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    for p in ["hey claude ", "hi claude ", "ok claude ", "claude ", "please ", "hey "] {
        if let Some(r) = s.strip_prefix(p) { s = r.to_string() }
    }
    s.strip_suffix(" please").map(str::to_string).unwrap_or(s).replace("what's", "what is").replace("whats", "what is")
}

/// Questions answered on this PC in well under a second. Anything fancier goes to Claude.
pub fn quick(q: &str) -> Option<Quick> {
    let s = normalize(q);
    Some(match s.as_str() {
        "what time is it" | "what is the time" | "time" | "the time" | "time check" => Quick::Time,
        "what is the date" | "what day is it" | "what is today's date" | "today's date" | "date" | "what is today" => Quick::Date,
        "volume up" | "turn it up" | "louder" | "turn up the volume" | "turn the volume up" => Quick::VolumeUp,
        "volume down" | "turn it down" | "quieter" | "turn down the volume" | "turn the volume down" => Quick::VolumeDown,
        "mute" | "unmute" | "toggle mute" | "mute the sound" | "mute sound" => Quick::Mute,
        "lock" | "lock my pc" | "lock the pc" | "lock my computer" | "lock the computer" | "lock screen" | "lock my screen" => Quick::Lock,
        _ => return weather(&s),
    })
}

/// "weather", "what is the weather like today", "how's the weather in tokyo" (current conditions only).
fn weather(s: &str) -> Option<Quick> {
    let mut r = s;
    for p in ["what is ", "how is ", "how's ", "hows ", "the "] {
        r = r.strip_prefix(p).unwrap_or(r);
    }
    let mut r = r.strip_prefix("weather")?;
    for p in [" like", " today", " now", " right now", " outside"] {
        r = r.strip_prefix(p).unwrap_or(r);
    }
    match r.strip_prefix(" in ") {
        None if r.is_empty() => Some(Quick::Weather(String::new())),
        Some(place) if !place.is_empty() && place.split(' ').count() <= 4 => Some(Quick::Weather(place.to_string())),
        _ => None,
    }
}

/// Runs a quick answer. None means it couldn't (e.g. offline): let Claude handle it.
pub fn run(q: Quick) -> Option<String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
    let tap = |vk: u16, times: usize| unsafe {
        let mut keys: Vec<INPUT> = Vec::new();
        for _ in 0..times {
            for up in [0, KEYEVENTF_KEYUP] {
                let mut i: INPUT = std::mem::zeroed();
                i.r#type = INPUT_KEYBOARD;
                i.Anonymous.ki.wVk = vk;
                i.Anonymous.ki.dwFlags = up;
                keys.push(i);
            }
        }
        SendInput(keys.len() as u32, keys.as_ptr(), size_of::<INPUT>() as i32); // media keys: global, never typed text
    };
    let now = unsafe {
        let mut t = std::mem::zeroed();
        windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t);
        t
    };
    Some(match q {
        Quick::Time => format!("It's {}.", clock(now.wHour, now.wMinute)),
        Quick::Date => {
            const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
            const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
            format!("It's {}, {} {}.", DAYS[now.wDayOfWeek as usize % 7], MONTHS[(now.wMonth as usize + 11) % 12], now.wDay)
        }
        Quick::Weather(place) => {
            // Only letters/digits/spaces/commas reach the URL; curl gets it as one argument (no shell).
            let place: String = place.chars().filter(|c| c.is_alphanumeric() || *c == ' ' || *c == ',').collect::<String>().replace(' ', "+");
            let out = Command::new("curl.exe")
                .args(["-s", "-m", "6", &format!("https://wttr.in/{place}?format=%C,+%t+(feels+like+%f)")])
                .creation_flags(NO_WINDOW).stdin(Stdio::null()).output().ok()?;
            let s = String::from_utf8_lossy(&out.stdout).trim().replace('+', "");
            if !out.status.success() || s.is_empty() || s.contains('<') || s.to_lowercase().contains("unknown") { return None }
            s
        }
        Quick::VolumeUp => { tap(VK_VOLUME_UP, 5); "Volume up.".into() }
        Quick::VolumeDown => { tap(VK_VOLUME_DOWN, 5); "Volume down.".into() }
        Quick::Mute => { tap(VK_VOLUME_MUTE, 1); "Toggled mute.".into() }
        Quick::Lock => { unsafe { windows_sys::Win32::System::Shutdown::LockWorkStation() }; "Locked.".into() }
    })
}

fn clock(h: u16, m: u16) -> String {
    format!("{}:{m:02} {}", if h % 12 == 0 { 12 } else { h % 12 }, if h < 12 { "AM" } else { "PM" })
}

// ---- screen snapshot -------------------------------------------------------------------------------------

static SNAP_AT: Mutex<Option<SystemTime>> = Mutex::new(None);

fn snapshot_path() -> PathBuf { std::env::temp_dir().join("crab-screen.png") }

/// "What's this error?": the question is about what's on screen.
pub fn refers_to_screen(q: &str) -> bool {
    let s = format!(" {} ", normalize(q));
    [" this ", " screen ", " error ", " here ", " these ", " looking at ", " this window ", " what am i ", " on my screen "]
        .iter().any(|w| s.contains(w))
}

/// Grabs the window the user was in (in the background, while they type). Only numbers reach PowerShell.
pub fn capture(left: i32, top: i32, right: i32, bottom: i32) {
    let (w, h) = (right - left, bottom - top);
    if w < 50 || h < 50 { return }
    let path = snapshot_path();
    let _ = std::fs::remove_file(&path);
    *SNAP_AT.lock().unwrap() = Some(SystemTime::now());
    let script = format!(
        "Add-Type -AssemblyName System.Drawing; Add-Type -Name D -Namespace D -MemberDefinition '[DllImport(\"user32.dll\")] public static extern bool SetProcessDPIAware();'; \
         [D.D]::SetProcessDPIAware() | Out-Null; $b = New-Object Drawing.Bitmap {w},{h}; $g = [Drawing.Graphics]::FromImage($b); \
         $g.CopyFromScreen({left},{top},0,0,$b.Size); $b.Save($env:CRAB_SNAP)"
    );
    let _ = Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &script]).env("CRAB_SNAP", &path)
        .creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// The latest snapshot's path once it's written (waits up to 3 s), if it's from the current summon.
pub fn snapshot() -> Option<String> {
    let taken = (*SNAP_AT.lock().unwrap())?;
    let path = snapshot_path();
    let end = Instant::now() + Duration::from_secs(3);
    while Instant::now() < end {
        if std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|t| t >= taken - Duration::from_secs(1)) {
            std::thread::sleep(Duration::from_millis(150)); // let the PNG finish flushing
            return Some(path.to_string_lossy().into_owned());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

// ---- proactive pings -------------------------------------------------------------------------------------

/// (battery %, on AC power). None on desktops without a battery.
pub fn battery() -> Option<(u8, bool)> {
    use windows_sys::Win32::System::Power::*;
    let mut s: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
    if unsafe { GetSystemPowerStatus(&mut s) } == 0 || s.BatteryLifePercent > 100 || s.BatteryFlag & 128 != 0 { return None }
    Some((s.BatteryLifePercent, s.ACLineStatus == 1))
}

/// Warn once at 20% and once at 10% per discharge; plugging in re-arms it. `armed` is the last level warned at.
pub fn battery_ping(pct: u8, on_ac: bool, armed: &mut u8) -> Option<String> {
    if on_ac { *armed = 100; return None }
    for level in [10, 20] {
        if pct <= level && *armed > level {
            *armed = level;
            return Some(format!("Battery {pct}%, plug in soon?"));
        }
    }
    None
}

/// New files landing in Downloads, reported once their size stops changing.
#[derive(Default)]
pub struct Downloads { started: bool, seen: HashMap<String, u64>, reported: Vec<String> }

impl Downloads {
    pub fn poll(&mut self, dir: &std::path::Path) -> Option<String> {
        let entries: Vec<(String, u64)> = std::fs::read_dir(dir).ok()?.flatten()
            .filter_map(|e| Some((e.file_name().to_string_lossy().into_owned(), e.metadata().ok().filter(|m| m.is_file())?.len())))
            .collect();
        let first = !self.started;
        self.started = true;
        let mut done = None;
        for (name, len) in entries {
            let partial = [".crdownload", ".part", ".tmp", ".partial", ".download"].iter().any(|x| name.to_lowercase().ends_with(x));
            let before = self.seen.insert(name.clone(), len);
            if first || partial || len == 0 || self.reported.contains(&name) { if first { self.reported.push(name) } continue }
            if before == Some(len) && done.is_none() {
                self.reported.push(name.clone());
                done = Some(name);
            }
        }
        done.map(|n| format!("Downloaded {n}"))
    }
}

// ---- phone handoff ---------------------------------------------------------------------------------------

/// No keyboard/mouse input for 3 minutes (or the PC is locked, which also stops input).
pub fn away() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut li = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if unsafe { GetLastInputInfo(&mut li) } == 0 { return false }
    let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount() };
    now.wrapping_sub(li.dwTime) >= 180_000
}

/// Sends `text` to the user's Telegram chat through OpenClaw's bot. Runs node directly (no cmd.exe), so the
/// text is one argument and can't be read as commands. Fire and forget.
pub fn send_phone(chat: String, text: String) {
    std::thread::spawn(move || {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        let state = format!("{home}\\.openclaw-crab");
        let entry = format!("{}\\npm\\node_modules\\openclaw\\openclaw.mjs", std::env::var("APPDATA").unwrap_or_default());
        let text: String = text.chars().take(3500).collect();
        let _ = Command::new("node")
            .args([entry.as_str(), "message", "send", "--channel", "telegram", "-t", &chat, "-m", &text])
            .env("OPENCLAW_STATE_DIR", &state).env("OPENCLAW_CONFIG_PATH", format!("{state}\\openclaw.json"))
            .creation_flags(NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_answers_only_simple_questions() {
        assert_eq!(quick("What time is it?"), Some(Quick::Time));
        assert_eq!(quick("hey claude, what's the date"), Some(Quick::Date));
        assert_eq!(quick("What's the weather like today?"), Some(Quick::Weather(String::new())));
        assert_eq!(quick("how's the weather in New York"), Some(Quick::Weather("new york".into())));
        assert_eq!(quick("Lock my PC please"), Some(Quick::Lock));
        assert_eq!(quick("will it rain tomorrow"), None);
        assert_eq!(quick("weather tomorrow in paris"), None);
        assert_eq!(quick("what time is it in tokyo"), None); // needs Claude
        assert_eq!(quick("lock the door with home assistant"), None);
    }

    #[test]
    fn clock_is_12_hour() {
        assert_eq!(clock(0, 5), "12:05 AM");
        assert_eq!(clock(12, 0), "12:00 PM");
        assert_eq!(clock(19, 52), "7:52 PM");
    }

    #[test]
    fn screen_questions_are_spotted() {
        assert!(refers_to_screen("what's this error?"));
        assert!(refers_to_screen("summarize this"));
        assert!(!refers_to_screen("what's the capital of france"));
    }

    #[test]
    fn battery_warns_once_per_level() {
        let mut armed = 100;
        assert_eq!(battery_ping(50, false, &mut armed), None);
        assert!(battery_ping(19, false, &mut armed).is_some());
        assert_eq!(battery_ping(18, false, &mut armed), None);
        assert!(battery_ping(9, false, &mut armed).is_some());
        assert_eq!(battery_ping(9, true, &mut armed), None);
        assert!(battery_ping(20, false, &mut armed).is_some()); // re-armed by charging
    }

    #[test]
    fn downloads_report_new_finished_files_once() {
        let dir = std::env::temp_dir().join(format!("crab-dl-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("old.zip"), b"x").unwrap();
        let mut d = Downloads::default();
        assert_eq!(d.poll(&dir), None); // existing files are ignored
        std::fs::write(dir.join("new.pdf.crdownload"), b"half").unwrap();
        std::fs::write(dir.join("new.pdf"), b"done").unwrap();
        assert_eq!(d.poll(&dir), None); // seen once: still might be growing
        assert_eq!(d.poll(&dir).as_deref(), Some("Downloaded new.pdf"));
        assert_eq!(d.poll(&dir), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
