// A little Claude crab that lives on the left of the Windows taskbar.
// Copilot key (or click the crab, or say "Hey Claude") to ask, Enter to send. The reply streams
// into a popup; a dot on the crab means an answer is waiting. Right-click the crab for options.
#![windows_subsystem = "windows"]

mod ask;
mod extras;
mod jobs;
mod life;
mod md;
mod projects;
mod studio_window;
mod voice;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::{Dwm::*, Gdi::*};
use windows_sys::Win32::System::{LibraryLoader::*, Registry::*, Threading::{AttachThreadInput, CreateMutexW, GetCurrentThreadId}};
use windows_sys::Win32::UI::Controls::{EM_LINESCROLL, EM_SETSEL, NMHDR};
use windows_sys::Win32::UI::{HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*};

const fn rgb(r: u32, g: u32, b: u32) -> u32 { r | g << 8 | b << 16 }
const ORANGE: u32 = rgb(217, 119, 87);
const EYE: u32 = rgb(24, 24, 24);
const KEY: u32 = rgb(255, 0, 255); // colour-keyed to fully transparent, so the real taskbar shows through
const TICK_MS: u32 = 80;
const WM_ANSWER: u32 = WM_APP; // reply finished
const WM_ANSWER_PART: u32 = WM_APP + 2; // more of the reply streamed in
const WM_HOTKEY_COPILOT: u32 = WM_APP + 1;
const RESTART_TIMER: usize = 2;
// RichEdit (richedit.h), not in windows-sys.
const EM_SETBKGNDCOLOR: u32 = WM_USER + 67;
const EM_SETTEXTEX: u32 = WM_USER + 97;
const EM_REQUESTRESIZE: u32 = WM_USER + 65;
const EM_SETEVENTMASK: u32 = WM_USER + 69;
const ENM_REQUESTRESIZE: isize = 0x0004_0000;
const EN_REQUESTRESIZE: u32 = 0x0701;
#[repr(C)]
struct SETTEXTEX { flags: u32, codepage: u32 }
#[repr(C)]
struct REQRESIZE { nmhdr: NMHDR, rc: RECT }
const EM_FINDTEXTEXW: u32 = WM_USER + 124;
const EM_EXLINEFROMCHAR: u32 = WM_USER + 54;
#[repr(C)]
struct FINDTEXTEXW { min: i32, max: i32, text: *const u16, found_min: i32, found_max: i32 }
// Answer popup size (logical px): fixed width, height fits the answer up to FLY_MAX_H, then it scrolls.
const FLY_W: f32 = 340.0;
const FLY_MAX_H: f32 = 440.0;
const FLY_TOP_PAD: f32 = 42.0; // room for the "Claude" header
const FLY_BOTTOM_PAD: f32 = 58.0; // room for the reply box

static LIGHT: AtomicBool = AtomicBool::new(false);
static USAGE: Mutex<Option<Usage>> = Mutex::new(None);

/// Claude plan usage. `back` is when a maxed-out limit resets ("7:10 PM"), None while there's room left.
#[derive(Debug, PartialEq)]
struct Usage { session: f32, week: f32, back: Option<String>, session_reset: String, week_reset: String }

/// Parses the poller's "<session %>|<week %>|<back if maxed>|<session reset>|<week reset>" line.
fn parse_usage(s: &str) -> Option<Usage> {
    let mut it = s.trim().split('|').map(str::trim);
    let session = it.next()?.parse().ok()?;
    let week = it.next()?.parse().ok()?;
    let back = it.next().filter(|b| !b.is_empty()).map(String::from);
    let session_reset = it.next().unwrap_or_default().to_string();
    let week_reset = it.next().unwrap_or_default().to_string();
    Some(Usage { session, week, back, session_reset, week_reset })
}

/// Hovering the bar: "Session 62% ↻ 9:40 PM · Week 40% ↻ Wed 3 PM" (↻ = when it resets).

/// Longest first; the hover shows the first one that fits.
fn usage_texts(u: &Usage) -> Vec<String> {
    let when = |r: &str| if r.is_empty() { String::new() } else { format!(" \u{21BB} {r}") }; // ↻ = resets at
    vec![
        format!("Session {:.0}%{} \u{00B7} Week {:.0}%{}", u.session, when(&u.session_reset), u.week, when(&u.week_reset)),
        format!("Session {:.0}%{} \u{00B7} Week {:.0}%", u.session, when(&u.session_reset), u.week),
        format!("{:.0}%{} \u{00B7} wk {:.0}%", u.session, when(&u.session_reset), u.week),
    ]
}
static PART_PENDING: AtomicBool = AtomicBool::new(false); // coalesces streamed pieces into one repaint
static CONTEXT: Mutex<String> = Mutex::new(String::new()); // what the user was looking at when they summoned the crab
static SPEAK: AtomicBool = AtomicBool::new(false); // read typed replies aloud too (right-click > Speak typed replies)
static VOICE_TURN: AtomicBool = AtomicBool::new(false); // this reply answers "Hey Claude": say it out loud
/// A message sent while a reply was still coming: (text, typed in the popup, spoken). Sent when that reply ends.
static QUEUED: Mutex<Option<(String, bool, bool)>> = Mutex::new(None);
fn speaks() -> bool { SPEAK.load(Ordering::Relaxed) || VOICE_TURN.load(Ordering::Relaxed) }
const SETTINGS_KEY: &str = "Software\\ClaudeCrab";
const WM_WAKE: u32 = WM_APP + 3; // heard "Hey Claude": open the box, listening
const WM_WAKE_ASK: u32 = WM_APP + 5; // heard the question that followed (in WAKE_TEXT); empty = heard nothing
static WAKE_TEXT: Mutex<String> = Mutex::new(String::new());
const STUDIO_PORT: u16 = 43217; // Crab Studio, the Claude Code project window (studio\server.py)
const FLY_ALPHA: u8 = 242; // the chat window is a touch see-through
const SPEAK_LIMIT: usize = 1500; // stop reading a long reply aloud after this many characters
const WM_AGENT: u32 = WM_APP + 4; // a background agent started
const WM_BOOT: u32 = WM_APP + 6; // startup systems check finished (text in BOOT_TEXT)
const WM_HEAR: u32 = WM_APP + 9; // the voice listener: 0 false alarm, 1 that sounded like his name
const WM_SKY: u32 = WM_APP + 8; // weather mood fetched (wparam = Sky as usize + 1)
const WAKE_TIMER: usize = 4; // heard the question: send it after a short look
const ANIM_TIMER: usize = 3; // 15 ms while something is animating
const PING_JOB: u64 = u64::MAX; // bubble ids that aren't jobs
const CLIP_JOB: u64 = u64::MAX - 1;
const FILE_JOB: u64 = u64::MAX - 2;
const USAGE_JOB: u64 = u64::MAX - 3;
const THINKING: &str = "Thinking";
static ATTACH: Mutex<Vec<String>> = Mutex::new(Vec::new()); // files for the next question
static LAST_TURN: Mutex<Option<std::time::Instant>> = Mutex::new(None); // for warming the session up
const WARM_NOTE: &str = "[warm-up ping: the user just opened the taskbar crab and is about to ask something. Reply with only: ok]";
static WAKE_CHILD: Mutex<Option<std::process::Child>> = Mutex::new(None);
// First reply comes from a fast model; it hands hard tasks to the strong one, in the same conversation.
const SMART_MODEL: &str = "anthropic/claude-opus-5-5";
const ESCALATE: &str = "[[escalate]]";
const FAST_NOTE: &str = "[from the taskbar crab, a tiny popup. Be yourself, and short: one to three sentences unless he \
asks for detail. If this is a long job (building something, writing a lot of \
code, long research), say in a line what you'll do and end with [[escalate]]: a background agent does it while the chat \
stays free. For live info (weather, news, prices, what's on screen) check with a tool first.]";
/// Added when he asked out loud: the reply is read aloud.
const VOICE_NOTE: &str = "[he said this out loud and hears your reply spoken: one or two sentences, plain words, no \
markdown, lists or links. A [laugh], [chuckle] or [sigh] is fine where it's natural, rarely.]";

/// config.json next to the exe: {"model": ..., "voice": ...}. Written with the defaults on first run.
fn config(key: &str, default: &str) -> String {
    let path = data_path("config.json");
    if !path.exists() {
        let _ = std::fs::write(&path, format!("{{\n  \"model\": \"{SMART_MODEL}\",\n  \"voice\": \"am_puck\"\n}}\n"));
    }
    let cfg: serde_json::Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    cfg[key].as_str().filter(|v| !v.is_empty()).unwrap_or(default).to_string()
}

/// The chat's model (config "model"), read once.
fn chat_model() -> String {
    static M: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    M.get_or_init(|| config("model", SMART_MODEL)).clone()
}

/// Kokoro voice (config "voice"), e.g. am_puck, af_bella, am_michael, bm_george.
fn voice_name() -> String { config("voice", "am_puck") }
const MAX_MINIS: i32 = 3; // mini crabs drawn; more agents than that still run
fn agent_note(line: &str) -> String {
    format!("[you are a background agent started from the taskbar crab; the main assistant keeps chatting with the user \
while you work. The user was told: \"{line}\". Do the task fully, then report the result briefly.]")
}

/// Hides the escalation marker, including a partly streamed one at the end. Returns (text to show, escalate?).
fn split_marker(text: &str) -> (&str, bool) {
    if let Some(i) = text.find(ESCALATE) { return (text[..i].trim_end(), true) }
    let cut = (1..ESCALATE.len()).rev().find(|&k| text.ends_with(&ESCALATE[..k])).unwrap_or(0);
    (&text[..text.len() - cut], false)
}

fn file_name(path: &str) -> &str { path.rsplit('\\').next().unwrap_or(path) }

/// "report.pdf" or "3 files".
fn attach_label(files: &[String]) -> String {
    match files { [one] => file_name(one).to_string(), _ => format!("{} files", files.len()) }
}

/// The hidden notes the agent sees after the question.
fn with_files(q: &str, files: &[String]) -> String {
    if files.is_empty() { return q.to_string() }
    let q = if q.trim().is_empty() { "Take a look at the attached file(s)." } else { q };
    format!("{q}\n\n[attached files (read them from disk): {}]", files.join("; "))
}
/// One OpenClaw conversation per crab launch, so follow-ups keep context.
/// Short one-line replies ("On it, sent to an agent") show beside the crab instead of opening the popup.
fn inline_text(answer: &str) -> Option<String> {
    let t = answer.split("[[").next().unwrap_or("").trim().replace("**", "").replace('`', "");
    let structured = t.contains('\n') || t.contains('|') || t.starts_with("- ") || t.starts_with('#');
    (!t.is_empty() && t.chars().count() <= 160 && !structured).then_some(t)
}

/// First line of a reply, clipped, for "Agent done · …".
fn gist(answer: &str) -> String {
    let l = answer.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").replace("**", "").replace('#', "");
    if l.chars().count() > 48 { l.chars().take(47).collect::<String>() + "\u{2026}" } else { l }
}

static SESSION_ID: Mutex<String> = Mutex::new(String::new());
static LAST_ASK: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static NEW_THREAD: AtomicBool = AtomicBool::new(false);
static CLIP_NOTE: Mutex<String> = Mutex::new(String::new()); // copied text going along with a clipboard question
static BOOT_TEXT: Mutex<String> = Mutex::new(String::new());

/// The chat's OpenClaw session. After 20 idle minutes a fresh one starts, so old turns stop steering (and
/// slowing) new questions; the last few go along once as "use only if related", and OpenClaw keeps them all.
fn session() -> String {
    let mut s = SESSION_ID.lock().unwrap();
    let stale = LAST_ASK.lock().unwrap().is_some_and(|t| t.elapsed().as_secs() > 20 * 60);
    if s.is_empty() || stale {
        *s = format!("crab-taskbar-{}", life::unix_now());
        if stale {
            jobs::new_thread();
            NEW_THREAD.store(true, Ordering::Release);
            *LAST_ASK.lock().unwrap() = None;
        }
    }
    s.clone()
}

fn data_path(name: &str) -> std::path::PathBuf {
    std::env::current_exe().map(|e| e.with_file_name(name)).unwrap_or_else(|_| name.into())
}

thread_local! {
    static BAR: Cell<HWND> = Cell::new(null_mut());
    static EDIT: Cell<HWND> = Cell::new(null_mut());
    static FLY: Cell<HWND> = Cell::new(null_mut());
    static FLY_EDIT: Cell<HWND> = Cell::new(null_mut());
    static PILL_BR: Cell<HBRUSH> = Cell::new(null_mut());
    static FONT: Cell<HFONT> = Cell::new(null_mut());
    static BOLD: Cell<HFONT> = Cell::new(null_mut());
    static SMALL: Cell<HFONT> = Cell::new(null_mut()); // bubbles that don't quite fit shrink instead of "…"
    static SCALE: Cell<f32> = Cell::new(1.0);
    static FRAME: Cell<u32> = Cell::new(1);
    static WAVE_UNTIL: Cell<u32> = Cell::new(30); // wave hello on launch
    static FLY_HIDDEN_AT: Cell<u32> = Cell::new(0);
    static FLY_BOTTOM: Cell<i32> = Cell::new(0); // popup's bottom edge stays put above the taskbar
    static HOOK: Cell<HHOOK> = Cell::new(null_mut());
    static INSTANCE_LOCK: Cell<HANDLE> = Cell::new(null_mut());
    static TASKBAR_CREATED: Cell<u32> = Cell::new(0);
    static WORKING: Cell<bool> = Cell::new(false);
    static VOICED: Cell<bool> = Cell::new(false); // the next submit is a spoken question
    // Conversation mode: after a spoken reply, he can answer back without "Hey Claude". 1 = waiting for the voice
    // to finish; then the frame the follow-up window closes.
    static FOLLOW: Cell<u32> = Cell::new(0);
    static QUITTING: Cell<bool> = Cell::new(false); // user chose Quit: don't come back on WM_DESTROY
    static VIEW: Cell<u64> = Cell::new(0); // which job the popup shows: 0 = main chat, else a background agent
    static LISTENING: Cell<bool> = Cell::new(false); // after "Hey Claude", waiting for the spoken question
    static EDIT_PROC: Cell<WNDPROC> = Cell::new(None); // the edit's own wndproc, which edit_proc wraps
    static FLY_INPUT: Cell<HWND> = Cell::new(null_mut()); // the popup's reply box
    // A one-line reply shown beside the crab instead of in the popup, until frame BUBBLE_UNTIL.
    static BUBBLE: RefCell<String> = RefCell::new(String::new());
    static BUBBLE_UNTIL: Cell<u32> = Cell::new(0);
    static BUBBLE_JOB: Cell<u64> = Cell::new(0); // u64::MAX: a ping (battery, download), click just dismisses
    static DOWNLOADS: RefCell<extras::Downloads> = RefCell::new(extras::Downloads::default());
    static BATTERY_ARMED: Cell<u8> = Cell::new(100);
    static PENDING_PING: RefCell<Option<(String, String)>> = RefCell::new(None); // (text, url), held during games
    static BUBBLE_URL: RefCell<String> = RefCell::new(String::new()); // a ping that opens a link (meeting)
    static BUBBLE_ICON: Cell<&'static str> = Cell::new("\u{E8BD}");
    static CLIP_PENDING: RefCell<Option<(String, String)>> = RefCell::new(None); // (question, copied text)
    static MISSED: RefCell<Vec<String>> = RefCell::new(Vec::new()); // what happened while you were away
    static WAS_AWAY: Cell<bool> = Cell::new(false);
    static CPU: RefCell<life::Cpu> = RefCell::new(life::Cpu::default());
    static HOT: Cell<u8> = Cell::new(0); // consecutive busy CPU samples
    static OUTFIT: Cell<life::Outfit> = Cell::new(life::Outfit::None);
    static SKY: Cell<Option<life::Sky>> = Cell::new(None);
    static WATCH_UNTIL: Cell<u32> = Cell::new(0); // a reminder went off: tap the watch
    // Animations (wall-clock, so they stay quick whatever the tick rate).
    static FLY_ANIM: Cell<Option<std::time::Instant>> = Cell::new(None);
    static FLY_CLOSE: Cell<Option<std::time::Instant>> = Cell::new(None); // closing: fade + drop, then hide
    static AVATAR: Cell<Option<(life::Outfit, std::time::Instant)>> = Cell::new(None); // last Telegram photo sent
    static SPOKEN: Cell<usize> = Cell::new(0); // how much of the main reply (speakable text) has gone to the voice
    static BUBBLE_AT: Cell<Option<std::time::Instant>> = Cell::new(None);
    static HOP_AT: Cell<Option<std::time::Instant>> = Cell::new(None);
    static BOOT_AT: Cell<Option<std::time::Instant>> = Cell::new(None);
    static OUTFIT_AT: Cell<Option<std::time::Instant>> = Cell::new(None); // outfit change: poof
    static NEXT_THOUGHT: Cell<u32> = Cell::new(0);
    static REVEAL: Cell<f32> = Cell::new(1.0);
    static HEAR: Cell<u8> = Cell::new(0);
    static HEAR_UNTIL: Cell<u32> = Cell::new(0); // safety: relax if the listener goes silent
}

#[derive(Clone, Copy)]
struct Theme { pill: u32, border: u32, text: u32, hint: u32, panel: u32 }

fn theme() -> Theme {
    if LIGHT.load(Ordering::Relaxed) {
        Theme { pill: rgb(251, 251, 251), border: rgb(214, 214, 214), text: rgb(26, 26, 26), hint: rgb(110, 110, 110), panel: rgb(249, 249, 249) }
    } else {
        Theme { pill: rgb(50, 50, 50), border: rgb(68, 68, 68), text: rgb(240, 240, 240), hint: rgb(160, 160, 160), panel: rgb(36, 36, 36) }
    }
}

fn w(s: &str) -> Vec<u16> { s.encode_utf16().chain(Some(0)).collect() }
fn px(v: f32) -> i32 { (v * SCALE.get()).round() as i32 }
fn unit() -> i32 { px(3.0).max(2) } // one crab "pixel"
fn pill_rect(h: i32) -> RECT {
    let (x, ph) = (16 * unit() + px(14.0) + minis_shown() * (16 * mini_unit() + px(2.0)), px(32.0));
    RECT { left: x, top: (h - ph) / 2, right: x + px(240.0), bottom: (h - ph) / 2 + ph }
}

/// Indeterminate progress: where the sliding segment sits on a track of `len` px at `frame`.
fn segment(frame: u32, len: i32) -> (i32, i32) {
    let seg = (len / 3).max(1);
    let step = (len / 30).max(1);
    let pos = (frame as i32 * step) % (len + seg) - seg;
    (pos.max(0), (pos + seg).min(len))
}

unsafe fn fill(dc: HDC, r: RECT, col: u32) {
    let b = CreateSolidBrush(col);
    FillRect(dc, &r, b);
    DeleteObject(b);
}

#[derive(Clone, Copy, PartialEq)]
enum Pose { Idle, Typing, Ready, Watch, Listen }

/// Pixel crab with its top-left at (ox, oy), `c` screen px per crab pixel. `seed` de-syncs the mini crabs.
/// Rule of thumb: he only hops for things that need you (a reminder or meeting going off, or being
/// summoned). A finished reply is just a badge dot, no bouncing.
fn ready_hop(_pose: Pose, _seed: u32) -> i32 { 0 }

unsafe fn draw_crab(dc: HDC, ox: i32, oy: i32, c: i32, pose: Pose, wave: bool, seed: u32) {
    let f = FRAME.get() + seed * 7;
    // Ready: a little hop every ~2s, so a finished answer is noticeable without a popup stealing focus.
    let oy = oy - ready_hop(pose, seed) * c;
    let reveal = REVEAL.get();
    let r = |x: i32, y: i32, ww: i32, hh: i32, col: u32| unsafe {
        if reveal >= 1.0 {
            return fill(dc, RECT { left: ox + x * c, top: oy + y * c, right: ox + (x + ww) * c, bottom: oy + (y + hh) * c }, col);
        }
        // Booting: pixels land one by one in a scattered order.
        for cy in y..y + hh {
            for cx in x..x + ww {
                let hsh = ((cx * 73 + cy * 151 + 17) as u32).wrapping_mul(2_654_435_761) >> 22; // 0..1023
                if (hsh as f32) < reveal * 1024.0 {
                    fill(dc, RECT { left: ox + cx * c, top: oy + cy * c, right: ox + (cx + 1) * c, bottom: oy + (cy + 1) * c }, col)
                }
            }
        }
    };
    r(3, 2, 10, 7, ORANGE); // body
    let blink = f % 45 < 2 || f % 97 < 2;
    if pose == Pose::Typing {
        // Eyes down on the screen, hunched over a laptop, claws taking turns on the keys.
        r(5, 5, 1, 1, EYE);
        r(10, 5, 1, 1, EYE);
        let tap = (f / 2) % 2;
        r(1, 7 + tap as i32, 2, 1, ORANGE);
        r(13, 8 - tap as i32, 2, 1, ORANGE);
        r(4, 6, 8, 3, rgb(66, 66, 72)); // lid, back facing us
        r(7, 7, 2, 1, rgb(210, 210, 220)); // logo glow
        r(2, 9, 12, 1, rgb(150, 150, 158)); // base
        for x in [4, 6, 9, 11] { r(x, 10, 1, 1, ORANGE) }
        return;
    }
    if pose == Pose::Watch {
        // Out of usage: claw raised, checking a little watch, eyes on it.
        r(1, 4, 2, 1, ORANGE);
        r(1, 3, 1, 1, ORANGE);
        r(0, 1, 3, 2, rgb(236, 236, 240)); // watch face
        let (hx, hy) = if (f / 12) % 2 == 0 { (1, 1) } else { (2, 2) };
        r(hx, hy, 1, 1, EYE); // ticking hand
    } else {
        r(1, 5, 2, 2, ORANGE); // left arm
    }
    if pose == Pose::Listen {
        // Claw cupped behind his ear, eyes turned toward you, sound arriving.
        r(13, 5, 2, 1, ORANGE); // arm out, then up
        r(14, 2, 1, 3, ORANGE);
        r(13, 1, 1, 1, ORANGE); // open pincer
        r(15, 1, 1, 1, ORANGE);
        r(6, 4, 1, 2, EYE);
        r(11, 4, 1, 2, EYE);
        if jobs::agents().is_empty() && (f / 3) % 2 == 0 { // no mini crab beside him to collide with
            let hint = theme().hint;
            r(16, 2, 1, 3, hint);
        }
        for x in [4, 6, 9, 11] { r(x, 9, 1, 2, ORANGE) }
        return;
    }
    if wave {
        r(13, 3, 1, 2, ORANGE);
        if (f / 3) % 2 == 0 { r(14, 0, 1, 4, ORANGE) } else { r(14, 2, 2, 1, ORANGE); r(15, 0, 1, 2, ORANGE) }
    } else {
        r(13, 5, 2, 2, ORANGE);
    }
    for x in [4, 6, 9, 11] { r(x, 9, 1, 2, ORANGE) }
    if pose == Pose::Watch {
        r(4, 4, 1, 1, EYE); // glancing up-left at the watch
        r(9, 4, 1, 1, EYE);
    } else if blink {
        r(5, 5, 1, 1, EYE);
        r(10, 5, 1, 1, EYE);
    } else {
        r(5, 4, 1, 2, EYE);
        r(10, 4, 1, 2, EYE);
    }
    if pose == Pose::Ready {
        let d = (c * 2).max(px(5.0));
        let (br, pen) = (CreateSolidBrush(theme().text), CreatePen(PS_SOLID, 1, ORANGE));
        let (ob, op) = (SelectObject(dc, br), SelectObject(dc, pen));
        Ellipse(dc, ox, oy, ox + d, oy + d);
        SelectObject(dc, ob);
        SelectObject(dc, op);
        DeleteObject(br);
        DeleteObject(pen);
    }
}

fn mini_unit() -> i32 { (unit() * 3 / 5).max(2) }
fn mini_x(i: i32) -> i32 { px(4.0) + 16 * unit() + px(2.0) + i * (16 * mini_unit() + px(2.0)) }
/// Which mini crab (agent id) is at bar x-coordinate `x`.
fn mini_at(x: i32) -> Option<u64> {
    let w = 16 * mini_unit();
    jobs::agents().into_iter().take(MAX_MINIS as usize).enumerate()
        .find(|(i, _)| { let l = mini_x(*i as i32); x >= l && x < l + w })
        .map(|(_, a)| a.0)
}
fn minis_shown() -> i32 { (jobs::agents().len() as i32).min(MAX_MINIS) }

/// The main crab, mini crabs for background agents, and a thin plan-usage bar under the main crab.
unsafe fn round_pill(dc: HDC, p: RECT, fill_col: u32, edge: u32) {
    let (br, pen) = (CreateSolidBrush(fill_col), CreatePen(PS_SOLID, 1, edge));
    let (ob, op) = (SelectObject(dc, br), SelectObject(dc, pen));
    let ph = p.bottom - p.top;
    RoundRect(dc, p.left, p.top, p.right, p.bottom, ph, ph);
    SelectObject(dc, ob);
    SelectObject(dc, op);
    DeleteObject(br);
    DeleteObject(pen);
}

/// An orange Segoe Fluent glyph at `x`, then `text` up to `right`, vertically centred in `p`.
unsafe fn icon_text(dc: HDC, x: i32, right: i32, p: RECT, icon: &str, text: &str, col: u32) {
    let icons = CreateFontW(-px(13.0), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, w("Segoe Fluent Icons").as_ptr());
    let old = SelectObject(dc, icons);
    SetTextColor(dc, ORANGE);
    let mut ir = RECT { left: x, right: x + px(16.0), ..p };
    DrawTextW(dc, w(icon).as_ptr(), -1, &mut ir, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
    SelectObject(dc, FONT.get());
    let mut need = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    DrawTextW(dc, w(text).as_ptr(), -1, &mut need, DT_SINGLELINE | DT_CALCRECT | DT_NOPREFIX);
    if need.right > right - x - px(17.0) { SelectObject(dc, SMALL.get()); }
    SetTextColor(dc, col);
    let mut tr = RECT { left: x + px(17.0), right, ..p };
    DrawTextW(dc, w(text).as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_END_ELLIPSIS | DT_NOPREFIX);
    SelectObject(dc, old);
    DeleteObject(icons);
}

fn bubble() -> Option<String> { (FRAME.get() < BUBBLE_UNTIL.get()).then(|| BUBBLE.with_borrow(|b| b.clone())) }

unsafe fn set_bubble(job: u64, text: String, until: u32) {
    if bubble().is_none() { animate(&BUBBLE_AT) } // slide out from the crab
    BUBBLE.with_borrow_mut(|b| *b = text);
    BUBBLE_JOB.set(job);
    BUBBLE_UNTIL.set(until);
    BUBBLE_ICON.set("\u{E8BD}");
    BUBBLE_URL.with_borrow_mut(|u| u.clear());
    InvalidateRect(BAR.get(), null(), 0);
}

/// A notice (reminder, download, meeting…): its own icon, optional link, stays ~`secs`.
unsafe fn set_ping(text: String, url: String, icon: &'static str, secs: u32) {
    set_bubble(PING_JOB, text, FRAME.get() + secs * 1000 / TICK_MS);
    BUBBLE_ICON.set(icon);
    BUBBLE_URL.with_borrow_mut(|u| *u = url);
}

/// Long enough to read: ~5 s plus 60 ms a character, 6-20 s.
fn read_frames(text: &str) -> u32 { (5000 + 60 * text.chars().count() as u32).clamp(6000, 20_000) / TICK_MS }

/// Fits beside the crab whole (no "…")? Otherwise it belongs in the chat window.
unsafe fn bubble_fits(text: &str) -> bool {
    let mut rc: RECT = zeroed();
    GetClientRect(BAR.get(), &mut rc);
    let dc = GetDC(BAR.get());
    let old = SelectObject(dc, FONT.get());
    let ws: Vec<u16> = text.encode_utf16().collect();
    let mut sz = SIZE { cx: 0, cy: 0 };
    GetTextExtentPoint32W(dc, ws.as_ptr(), ws.len() as i32, &mut sz);
    SelectObject(dc, old);
    ReleaseDC(BAR.get(), dc);
    sz.cx <= rc.right - pill_rect(rc.bottom).left - px(56.0)
}

unsafe fn open_bubble() {
    BUBBLE_UNTIL.set(0);
    InvalidateRect(BAR.get(), null(), 0);
    match BUBBLE_JOB.get() {
        0 => show_answer(),
        PING_JOB => {
            let url = BUBBLE_URL.with_borrow(|u| u.clone());
            if url.starts_with("https://") { // only web links from calendars/agents, never local paths
                ShellExecuteW(null_mut(), w("open").as_ptr(), w(&url).as_ptr(), null(), null(), SW_SHOWNORMAL);
            }
        }
        FILE_JOB => focus_input(),
        USAGE_JOB => {}
        CLIP_JOB => {
            if let Some((q, text)) = CLIP_PENDING.with_borrow_mut(|c| c.take()) {
                *CLIP_NOTE.lock().unwrap() = text.chars().take(6000).collect();
                SetWindowTextW(EDIT.get(), w(&q).as_ptr());
                submit(false);
            }
        }
        id => show_job(id),
    }
}

// ---- quick animations: popup fade/slide, bubble slide-out, summon hop, boot assembly ----------------------

type Clock = std::thread::LocalKey<Cell<Option<std::time::Instant>>>;

unsafe fn animate(slot: &'static Clock) {
    slot.set(Some(std::time::Instant::now()));
    SetTimer(BAR.get(), ANIM_TIMER, 15, None);
}

/// 0..1 progress of an animation lasting `ms`, None once it's over.
fn progress(slot: &'static Clock, ms: f32) -> Option<f32> {
    let p = slot.get()?.elapsed().as_secs_f32() * 1000.0 / ms;
    (p < 1.0).then_some(p)
}

fn ease_out(p: f32) -> f32 { 1.0 - (1.0 - p).powi(3) }

unsafe fn anim_step() {
    let fly = FLY.get();
    if let Some(t0) = FLY_ANIM.get() {
        // Open: rises 24 px with a slight overshoot while fading in.
        let p = (t0.elapsed().as_secs_f32() * 1000.0 / 190.0).min(1.0);
        let (c1, c3) = (1.3f32, 2.3f32);
        let back = 1.0 + c3 * (p - 1.0).powi(3) + c1 * (p - 1.0).powi(2); // ease-out-back
        SetLayeredWindowAttributes(fly, 0, (FLY_ALPHA as f32 * ease_out(p)) as u8, LWA_ALPHA);
        let mut r: RECT = zeroed();
        GetWindowRect(fly, &mut r);
        let y = FLY_BOTTOM.get() - (r.bottom - r.top) + (px(24.0) as f32 * (1.0 - back)) as i32;
        SetWindowPos(fly, null_mut(), r.left, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        if p >= 1.0 { FLY_ANIM.set(None) }
    }
    if let Some(t0) = FLY_CLOSE.get() {
        // Close: quick fade while sinking 14 px, then hide.
        let p = (t0.elapsed().as_secs_f32() * 1000.0 / 130.0).min(1.0);
        let e = p * p;
        SetLayeredWindowAttributes(fly, 0, (FLY_ALPHA as f32 * (1.0 - e)) as u8, LWA_ALPHA);
        let mut r: RECT = zeroed();
        GetWindowRect(fly, &mut r);
        SetWindowPos(fly, null_mut(), r.left, FLY_BOTTOM.get() - (r.bottom - r.top) + (px(14.0) as f32 * e) as i32, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        if p >= 1.0 { FLY_CLOSE.set(None); ShowWindow(fly, SW_HIDE); }
    }
    let bar_busy = progress(&BUBBLE_AT, 160.0).is_some() || progress(&HOP_AT, 260.0).is_some() || progress(&BOOT_AT, 900.0).is_some() || progress(&OUTFIT_AT, 380.0).is_some();
    InvalidateRect(BAR.get(), null(), 0);
    if !bar_busy && FLY_ANIM.get().is_none() && FLY_CLOSE.get().is_none() { KillTimer(BAR.get(), ANIM_TIMER); }
}

/// Little extras on the main crab: weather, gaming shades, a hot CPU, late-night sleepiness.
unsafe fn draw_moods(dc: HDC, ox: i32, oy: i32, c: i32, pose: Pose, wave: bool) {
    let f = FRAME.get();
    let oy = oy - ready_hop(pose, 0) * c; // stay on him while he hops
    let r = |x: i32, y: i32, ww: i32, hh: i32, col: u32| fill(dc, RECT { left: ox + x * c, top: oy + y * c, right: ox + (x + ww) * c, bottom: oy + (y + hh) * c }, col);
    let idle = pose == Pose::Idle || pose == Pose::Ready;
    match SKY.get() {
        Some(life::Sky::Rain | life::Sky::Storm) => {
            if idle && !wave { // umbrella held in his left claw
                r(2, -1, 1, 6, rgb(120, 120, 128));
                r(-2, -2, 9, 1, rgb(70, 130, 220));
                r(-1, -3, 7, 1, rgb(70, 130, 220));
                r(1, -4, 3, 1, rgb(70, 130, 220));
            }
            for (i, x) in [7, 10, 13].iter().enumerate() { r(*x, ((f / 2 + i as u32 * 2) % 4) as i32 - 3, 1, 1, rgb(120, 180, 255)) } // falling past his head
            if SKY.get() == Some(life::Sky::Storm) && f % 90 < 2 { r(15, 0, 1, 3, rgb(255, 230, 90)) } // lightning
        }
        Some(life::Sky::Snow) => {
            for (i, x) in [5, 15, 10, 8].iter().enumerate() { r(*x, ((f / 4 + i as u32 * 4) % 4) as i32 - 3, 1, 1, rgb(240, 240, 250)) }
        }
        _ => {}
    }
    let outfit = OUTFIT.get();
    let face = idle && !wave; // eyes are where face gear expects them
    draw_outfit(dc, ox, oy, c, outfit, face);
    let shades = outfit == life::Outfit::Gamer || SKY.get() == Some(life::Sky::Hot) && outfit == life::Outfit::None;
    if shades && idle {
        let dark = rgb(22, 22, 26);
        r(4, 4, 3, 2, dark);
        r(9, 4, 3, 2, dark);
        r(7, 4, 2, 1, dark);
        r(4, 4, 1, 1, rgb(200, 200, 210)); // glint
    } else if pose == Pose::Idle && !wave && late_night() {
        r(5, 4, 1, 1, ORANGE); // droopy eyes
        r(10, 4, 1, 1, ORANGE);
        if f % 160 < 20 { r(7, 7, 2, 1, EYE) } // yawn
        if (f / 10) % 3 == 0 { r(14, 0, 1, 1, theme().hint) } else if (f / 10) % 3 == 1 { r(15, -1, 1, 1, theme().hint) }
    }
    if HOT.get() >= 2 && !wave && idle { r(13, 2 + ((f / 3) % 3) as i32, 1, 1, rgb(120, 190, 255)) } // sweat drop down his side
    if f < HEAR_UNTIL.get() && HEAR.get() == 2 && pose != Pose::Typing {
        for i in 0..3 { if (f / 3) % 3 >= i as u32 { r(6 + i * 2, 0, 1, 1, theme().hint) } } // "..." while transcribing
    }
}

/// Clothes for what you're doing, plus a seasonal hat when nothing else is on his head.
unsafe fn draw_outfit(dc: HDC, ox: i32, oy: i32, c: i32, outfit: life::Outfit, face: bool) {
    use life::Outfit::*;
    let r = |x: i32, y: i32, ww: i32, hh: i32, col: u32| fill(dc, RECT { left: ox + x * c, top: oy + y * c, right: ox + (x + ww) * c, bottom: oy + (y + hh) * c }, col);
    let (dark, grey, white) = (rgb(40, 40, 46), rgb(150, 150, 160), rgb(240, 240, 245));
    let band = rgb(120, 120, 132);
    let headphones = |cups: u32| {
        r(4, 0, 8, 1, band);
        r(3, 1, 1, 1, band);
        r(12, 1, 1, 1, band);
        r(2, 2, 1, 3, cups);
        r(13, 2, 1, 3, cups);
    };
    match outfit {
        Music => headphones(rgb(60, 200, 110)),
        Chat => {
            headphones(rgb(110, 120, 240));
            r(11, 7, 2, 1, grey); // mic boom to his mouth
        }
        Artist => { // beret
            r(4, 1, 7, 1, rgb(170, 30, 50));
            r(5, 0, 5, 1, rgb(170, 30, 50));
            r(7, -1, 1, 1, rgb(170, 30, 50));
        }
        _ if !face || matches!(SKY.get(), Some(life::Sky::Rain | life::Sky::Storm)) => {} // claw busy (umbrella, watch…)
        Coder => { // coffee in his left claw, steaming
            r(0, 3, 2, 1, rgb(110, 70, 40));
            r(0, 4, 2, 1, white);
            r(-1, 3, 1, 1, white);
            r(if FRAME.get() / 5 % 2 == 0 { 0 } else { 1 }, 2, 1, 1, grey);
        }
        Office => { // briefcase hanging from his left claw
            r(1, 7, 1, 1, dark);
            r(-1, 8, 4, 2, rgb(120, 75, 40));
            r(0, 8, 2, 1, rgb(150, 100, 55));
        }
        Video => { // popcorn
            r(0, 3, 2, 1, rgb(250, 235, 180));
            r(0, 4, 1, 1, rgb(210, 40, 45));
            r(1, 4, 1, 1, white);
        }
        _ => {}
    }
    let head_free = !matches!(outfit, Music | Chat | Artist | Plain | Santa);
    if outfit == Nightcap || head_free && late_night() { // nightcap
        r(4, 1, 8, 1, rgb(60, 80, 170));
        r(6, 0, 5, 1, rgb(60, 80, 170));
        r(10, -1, 2, 1, rgb(60, 80, 170));
        r(12, 0, 1, 1, white);
    } else if outfit == Santa || head_free && is_december() { // Santa hat
        let red = rgb(210, 40, 45);
        r(4, 1, 8, 1, white);
        r(5, 0, 6, 1, red);
        r(7, -1, 4, 1, red);
        r(11, -1, 1, 1, red);
        r(12, 0, 1, 1, white);
    }
}

fn is_december() -> bool {
    if RENDERING.load(Ordering::Relaxed) { return false }
    let mut st = unsafe { zeroed::<windows_sys::Win32::Foundation::SYSTEMTIME>() };
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut st) };
    st.wMonth == 12
}

static RENDERING: AtomicBool = AtomicBool::new(false); // --render: daytime, no season, so each tile shows its own look

fn late_night() -> bool {
    if RENDERING.load(Ordering::Relaxed) { return false }
    let h = (life::unix_now() + life::local_offset()).rem_euclid(86_400) / 3600;
    !(5..23).contains(&h)
}

/// What a mini crab's working on: a hard hat for code, a magnifier for research, a pencil for writing.
unsafe fn draw_hat(dc: HDC, ox: i32, oy: i32, c: i32, hat: life::Hat) {
    let r = |x: i32, y: i32, ww: i32, hh: i32, col: u32| fill(dc, RECT { left: ox + x * c, top: oy + y * c, right: ox + (x + ww) * c, bottom: oy + (y + hh) * c }, col);
    match hat {
        life::Hat::HardHat => {
            let y = rgb(245, 196, 40);
            r(5, 0, 6, 1, y);
            r(4, 1, 8, 1, y);
            r(3, 2, 10, 1, rgb(220, 170, 20));
        }
        life::Hat::Magnifier => {
            let g = rgb(190, 190, 198);
            r(12, 0, 3, 1, g);
            r(12, 2, 3, 1, g);
            r(12, 1, 1, 1, g);
            r(14, 1, 1, 1, g);
            r(13, 1, 1, 1, rgb(150, 200, 255));
            r(11, 3, 1, 1, g);
        }
        life::Hat::Pencil => {
            r(13, 0, 1, 1, rgb(240, 140, 160));
            r(13, 1, 1, 3, rgb(245, 196, 40));
            r(13, 4, 1, 1, rgb(60, 60, 60));
        }
        life::Hat::Plain => {}
    }
}

unsafe fn draw_crabs(dc: HDC, h: i32) {
    let c = unit();
    let oy = (h - 11 * c) / 2;
    let main_ready = jobs::with(0, |j| j.unread).unwrap_or(false);
    let usage = USAGE.lock().unwrap();
    let maxed = usage.as_ref().and_then(|u| u.back.clone());
    let tapping = FRAME.get() < WATCH_UNTIL.get();
    let listening = LISTENING.get();
    let pose = if WORKING.get() { Pose::Typing } else if listening { Pose::Listen } else if main_ready { Pose::Ready }
        else if maxed.is_some() || tapping { Pose::Watch } else { Pose::Idle };
    let poof = progress(&OUTFIT_AT, 380.0);
    let hop = progress(&HOP_AT, 260.0).map_or(0, |p| ((p * std::f32::consts::PI).sin() * 2.4 * c as f32) as i32);
    REVEAL.set(progress(&BOOT_AT, 900.0).map_or(1.0, ease_out));
    let wave = FRAME.get() < WAVE_UNTIL.get() && !matches!(pose, Pose::Typing | Pose::Listen);
    draw_crab(dc, px(4.0), oy - hop, c, pose, wave, 0);
    if REVEAL.get() >= 1.0 && poof.is_none_or(|p| p > 0.5) { draw_moods(dc, px(4.0), oy - hop, c, pose, wave) } // swap at the peak
    REVEAL.set(1.0);
    let mc = mini_unit();
    for (i, (id, running, unread)) in jobs::agents().into_iter().take(MAX_MINIS as usize).enumerate() {
        let pose = if running { Pose::Typing } else if unread { Pose::Ready } else { Pose::Idle };
        let (x, y) = (mini_x(i as i32), oy + 11 * c - 11 * mc);
        draw_crab(dc, x, y, mc, pose, false, id as u32);
        let hat = jobs::with(id, |j| life::hat_for(&j.question)).unwrap_or(life::Hat::Plain);
        draw_hat(dc, x, y, mc, hat);
    }
    if let Some(u) = usage.as_ref() {
        // Thresholds match Claude's own usage meter (warning 75%, critical 90%).
        let pct = if u.week >= 100.0 { 100.0 } else { u.session };
        let col = if pct >= 90.0 { rgb(224, 82, 72) } else if pct >= 75.0 { rgb(232, 170, 64) } else { rgb(92, 184, 122) };
        let (l, rt, y) = (px(4.0) + 3 * c, px(4.0) + 13 * c, oy + 11 * c + px(4.0));
        let hh = px(3.0).max(3);
        let track = if LIGHT.load(Ordering::Relaxed) { rgb(200, 200, 204) } else { rgb(92, 92, 98) };
        fill(dc, RECT { left: l, top: y, right: rt, bottom: y + hh }, track);
        let filled = l + ((rt - l) as f32 * (pct / 100.0).clamp(0.0, 1.0)) as i32;
        fill(dc, RECT { left: l, top: y, right: filled.max(l + 1), bottom: y + hh }, col);
        // End cap: where 100% is.
        let cap = px(1.5).max(2);
        fill(dc, RECT { left: rt, top: y - px(2.0), right: rt + cap, bottom: y + hh + px(2.0) }, theme().hint);
    }
    // Beside the crab (where the input pill opens): a short reply, else when a maxed-out limit comes back.
    let chip = bubble().map(|b| (BUBBLE_ICON.get(), b)).or(maxed.map(|b| ("\u{E823}", format!("back {b}"))));
    // Live "Thinking..." dots.
    let secs = LAST_ASK.lock().unwrap().map_or(0, |t| t.elapsed().as_secs());
    let chip = chip.map(|(i, l)| if l == THINKING {
        let dots = ".".repeat((FRAME.get() / 4 % 4) as usize);
        (i, if secs >= 2 { format!("{THINKING}{dots:<3} {secs}s") } else { format!("{THINKING}{dots}") })
    } else { (i, l) });
    if let Some((icon, label)) = chip.filter(|_| IsWindowVisible(EDIT.get()) == 0) {
        let p = pill_rect(h);
        SelectObject(dc, FONT.get());
        let mut m = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        DrawTextW(dc, w(&label).as_ptr(), -1, &mut m, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        let ch = px(26.0);
        let top = (h - ch) / 2;
        let mut br: RECT = zeroed();
        GetClientRect(BAR.get(), &mut br);
        let full = (p.left + px(46.0) + m.right).min(br.right - px(4.0)) - p.left;
        let grow = progress(&BUBBLE_AT, 160.0).map_or(1.0, ease_out); // slides out of the crab
        let chip = RECT { left: p.left, top, right: p.left + ((full as f32 * grow) as i32).max(ch), bottom: top + ch };
        let t = theme();
        round_pill(dc, chip, t.pill, t.border);
        icon_text(dc, chip.left + px(10.0), chip.right - px(12.0), chip, icon, &label, t.text);
    }
}

/// Polls Claude plan usage every 5 minutes (a PowerShell helper reads Claude Code's own login; the token never
/// passes through this process). Prints "<session %> <week %> [reset time if a limit is maxed]".
fn start_usage_poller() {
    std::thread::spawn(|| loop {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", USAGE_PS])
            .creation_flags(0x0800_0000)
            .output();
        let parsed = out.ok().and_then(|o| parse_usage(&String::from_utf8_lossy(&o.stdout)));
        *USAGE.lock().unwrap() = parsed;
        std::thread::sleep(std::time::Duration::from_secs(300));
    });
}

const USAGE_PS: &str = "$c = (Get-Content \"$env:USERPROFILE\\.claude\\.credentials.json\" -Raw | ConvertFrom-Json).claudeAiOauth; \
$r = Invoke-RestMethod https://api.anthropic.com/api/oauth/usage -TimeoutSec 20 \
-Headers @{ Authorization = \"Bearer $($c.accessToken)\"; 'anthropic-beta' = 'oauth-2025-04-20' }; \
$back = if ($r.seven_day.utilization -ge 100) { [DateTimeOffset]::Parse($r.seven_day.resets_at).LocalDateTime.ToString('ddd h:mm tt') } \
elseif ($r.five_hour.utilization -ge 100) { [DateTimeOffset]::Parse($r.five_hour.resets_at).LocalDateTime.ToString('h:mm tt') }; \
$at = { param($x, $f) if ($x.resets_at) { [DateTimeOffset]::Parse($x.resets_at).LocalDateTime.ToString($f) } }; \
\"$($r.five_hour.utilization)|$($r.seven_day.utilization)|$back|$(& $at $r.five_hour 'h:mm tt')|$(& $at $r.seven_day 'ddd h tt')\"";
unsafe fn paint(h: HWND) {
    let mut ps: PAINTSTRUCT = zeroed();
    let dc = BeginPaint(h, &mut ps);
    let mut rc: RECT = zeroed();
    GetClientRect(h, &mut rc);
    let mdc = CreateCompatibleDC(dc);
    let bmp = CreateCompatibleBitmap(dc, rc.right, rc.bottom);
    let old_bmp = SelectObject(mdc, bmp);
    let t = theme();
    SetBkMode(mdc, TRANSPARENT as i32);

    if h == BAR.get() {
        // Idle: just the crab; everything else is colour-keyed, so it's see-through and click-through.
        fill(mdc, rc, KEY);
        draw_crabs(mdc, rc.bottom);
        if IsWindowVisible(EDIT.get()) != 0 {
            let p = pill_rect(rc.bottom);
            round_pill(mdc, p, t.pill, t.border);
            let files = ATTACH.lock().unwrap();
            if !files.is_empty() {
                let x = p.left + px(12.0);
                icon_text(mdc, x, x + px(CHIP_W) - px(6.0), p, "\u{E723}", &attach_label(&files), t.hint); // paperclip
            }
        }
    } else {
        // Popup header: the question (muted, one line), and a thin progress line while the agent works.
        fill(mdc, rc, t.panel);
        let mut tr = RECT { left: px(16.0), top: px(8.0), right: px(32.0), bottom: px(32.0) };
        SelectObject(mdc, BOLD.get());
        SetTextColor(mdc, ORANGE);
        DrawTextW(mdc, w("\u{273B}").as_ptr(), -1, &mut tr, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
        SelectObject(mdc, FONT.get());
        let (q, running) = jobs::with(VIEW.get(), |j| (j.question.clone(), j.running)).unwrap_or_default();
        if VIEW.get() == 0 {
            // "Claude ▾" opens the projects dropdown (Studio); "Clear" empties the chat.
            // Styled like the "Clear" button (Fluent icon + muted label) so the header buttons match.
            let tr = fly_title_rect(rc);
            icon_text(mdc, tr.left, tr.right, tr, "\u{E8B7}", "Projects \u{25BE}", t.hint); // folder
            let cr = fly_clear_rect(rc);
            icon_text(mdc, cr.left + px(6.0), cr.right, cr, "\u{E74D}", "Clear", t.hint); // trash can
        } else {
            let mut qr = RECT { left: px(34.0), top: px(8.0), right: rc.right - px(16.0), bottom: px(32.0) };
            SetTextColor(mdc, t.hint);
            DrawTextW(mdc, w(&format!("Agent \u{00B7} {q}")).as_ptr(), -1, &mut qr, DT_SINGLELINE | DT_VCENTER | DT_LEFT | DT_END_ELLIPSIS | DT_NOPREFIX);
        }
        if running {
            let (l, r) = (px(16.0), rc.right - px(16.0));
            let (a, b) = segment(FRAME.get(), r - l);
            let y = px(FLY_TOP_PAD) - px(6.0);
            fill(mdc, RECT { left: l + a, top: y, right: l + b, bottom: y + px(2.0).max(2) }, ORANGE);
        }
        // Reply box: "›" prompt, attachment chip, then the edit control (a child, placed by layout_fly_input).
        let ip = fly_input_rect(rc);
        round_pill(mdc, ip, t.pill, t.border);
        SelectObject(mdc, BOLD.get());
        SetTextColor(mdc, ORANGE);
        let mut gr = RECT { left: ip.left + px(14.0), right: ip.left + px(28.0), ..ip };
        DrawTextW(mdc, w("\u{203A}").as_ptr(), -1, &mut gr, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
        let files = ATTACH.lock().unwrap();
        if !files.is_empty() {
            let x = ip.left + px(28.0);
            icon_text(mdc, x, x + px(CHIP_W) - px(6.0), ip, "\u{E723}", &attach_label(&files), t.hint);
        }
    }

    BitBlt(dc, 0, 0, rc.right, rc.bottom, mdc, 0, 0, SRCCOPY);
    SelectObject(mdc, old_bmp);
    DeleteObject(bmp);
    DeleteDC(mdc);
    EndPaint(h, &ps);
}

/// Conversation mode, run every frame: once the spoken reply has finished, open an 8 s window in which wake.ps1
/// takes anything said (no "Hey Claude") as the next question, with the crab's ears up; close it after.
unsafe fn follow_up_tick() {
    let f = FOLLOW.get();
    if f == 0 { return }
    let path = data_path("followup.txt");
    if f == 1 {
        if !voice::idle() { return }
        let until = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64 + 8000).unwrap_or(0);
        let _ = std::fs::write(&path, until.to_string());
        FOLLOW.set(FRAME.get() + 8000 / TICK_MS + 1);
        LISTENING.set(true);
        InvalidateRect(EDIT.get(), null(), 1);
    } else if FRAME.get() >= f || WORKING.get() {
        end_follow_up();
    }
}

/// Closes the follow-up window (time's up, he typed, or a new question went in).
unsafe fn end_follow_up() {
    if FOLLOW.replace(0) == 0 { return }
    let _ = std::fs::remove_file(data_path("followup.txt"));
    if !WORKING.get() && LISTENING.replace(false) { InvalidateRect(EDIT.get(), null(), 1); }
}

unsafe fn tick() {
    let f = FRAME.get() + 1;
    FRAME.set(f);
    follow_up_tick();
    if jobs::with(VIEW.get(), |j| j.running).unwrap_or(false) && IsWindowVisible(FLY.get()) != 0 {
        let hdr = RECT { left: 0, top: px(FLY_TOP_PAD) - px(8.0), right: px(FLY_W), bottom: px(FLY_TOP_PAD) };
        InvalidateRect(FLY.get(), &hdr, 0); // animate the progress line only
    }
    if f % 62 == 0 { pings() }
    if f % 750 == 300 { update_avatar() } // ~1 min
    if f % 11_250 == 125 { poll_calendar() } // every 15 min (first ~10 s after start)
    if f % 22_500 == 60 { poll_sky() } // every 30 min
    if f % 3750 == 0 { install_hook() } // ~5 min: Windows silently drops LL hooks after a stall (e.g. resume)
    if f % 12 == 0 {
        // Stay above the taskbar, but get out of the way of fullscreen apps/games/presentations.
        let hide = fullscreen_busy();
        ShowWindow(BAR.get(), if hide { SW_HIDE } else { SW_SHOWNOACTIVATE });
        if !hide { SetWindowPos(BAR.get(), HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE); }
    }
    InvalidateRect(BAR.get(), null(), 0);
}

unsafe fn fullscreen_busy() -> bool {
    let mut st: QUERY_USER_NOTIFICATION_STATE = 0;
    SHQueryUserNotificationState(&mut st);
    st == QUNS_BUSY || st == QUNS_RUNNING_D3D_FULL_SCREEN || st == QUNS_PRESENTATION_MODE
}

unsafe fn install_hook() {
    if !HOOK.get().is_null() { UnhookWindowsHookEx(HOOK.get()); }
    // Low-level hooks are called on this thread's message loop, so kb_hook can touch the thread_locals.
    HOOK.set(SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), GetModuleHandleW(null()), 0));
}

/// Position and DPI are computed once at startup; when displays, DPI or the taskbar change, start fresh.
unsafe fn restart() {
    restart_process();
    DestroyWindow(BAR.get());
}

unsafe fn restart_process() {
    QUITTING.set(true); // only one replacement
    CloseHandle(INSTANCE_LOCK.get()); // let the new copy past the single-instance check
    stop_wake_listener();
    if let Ok(exe) = std::env::current_exe() { let _ = std::process::Command::new(exe).spawn(); }
}

/// Only for user-initiated actions (hotkey, click). Windows refuses SetForegroundWindow from a background
/// app unless we share the foreground thread's input state for a moment.
unsafe fn take_foreground(h: HWND) {
    let (me, fg) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), null_mut()));
    let attached = fg != me && AttachThreadInput(me, fg, 1) != 0;
    SetForegroundWindow(h);
    if attached { AttachThreadInput(me, fg, 0); }
}

/// Summon: expand the input pill next to the crab (while a reply is in progress, show that instead).
unsafe fn focus_input() {
    if WORKING.get() { return show_answer() }
    if IsWindowVisible(EDIT.get()) == 0 { remember_context(); animate(&HOP_AT) }
    ShowWindow(FLY.get(), SW_HIDE);
    ShowWindow(EDIT.get(), SW_SHOW);
    take_foreground(BAR.get());
    SetFocus(EDIT.get());
    InvalidateRect(BAR.get(), null(), 0);
}

/// Note the window the user was in before summoning, so "summarize this" / "what's this error" has a referent.
unsafe fn remember_context() {
    let fg = GetForegroundWindow();
    let mut ctx = String::new();
    if !fg.is_null() && fg != BAR.get() && fg != FLY.get() {
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, cls.as_mut_ptr(), 64) as usize;
        let cls = String::from_utf16_lossy(&cls[..n]);
        let mut title = [0u16; 512];
        let n = GetWindowTextW(fg, title.as_mut_ptr(), 512) as usize;
        let title = String::from_utf16_lossy(&title[..n]);
        let mut pid = 0;
        GetWindowThreadProcessId(fg, &mut pid);
        let exe = process_name(pid);
        if !matches!(cls.as_str(), "Shell_TrayWnd" | "Progman" | "WorkerW") && !title.is_empty() {
            ctx = format!("{title} ({exe})");
        }
    }
    if !ctx.is_empty() {
        let mut r: RECT = zeroed();
        GetWindowRect(fg, &mut r);
        extras::capture(r.left, r.top, r.right, r.bottom); // for "what's this?", sent only if asked about
    }
    *CONTEXT.lock().unwrap() = ctx;
    if !WORKING.get() { warm_up() }
}

/// Claude Code takes ~6 s to start a session's first turn and ~3 s after. Warm it while the user is typing.
fn warm_up() {
    let mut last = LAST_TURN.lock().unwrap();
    let fresh_thread = LAST_ASK.lock().unwrap().is_some_and(|t| t.elapsed().as_secs() > 20 * 60);
    if last.is_some_and(|t| t.elapsed().as_secs() < 300) && !fresh_thread { return }
    *last = Some(std::time::Instant::now());
    drop(last);
    let s = session();
    std::thread::spawn(move || { let _ = ask::ask(WARM_NOTE, &s, Some(&chat_model()), false, |_| {}); });
}

/// "Online · gateway ✓ · voice ✓ · 12% used", shown once the crab has assembled.
fn boot_check(bar: isize) {
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let gateway = ask::gateway().is_some_and(|(p, _)| ask::gateway_up(p));
        let voice = WAKE_CHILD.lock().unwrap().is_some();
        let mark = |ok: bool| if ok { "\u{2713}" } else { "\u{2717}" };
        let mut s = format!("Online \u{00B7} gateway {} \u{00B7} voice {}", mark(gateway), mark(voice));
        if let Some(u) = USAGE.lock().unwrap().as_ref() { s += &format!(" \u{00B7} {:.0}% used", u.session) }
        *BOOT_TEXT.lock().unwrap() = s;
        unsafe { PostMessageW(bar as HWND, WM_BOOT, 0, 0) };
    });
}

fn setting_str(name: &str) -> Option<String> {
    let mut buf = [0u16; 128];
    let mut n = (buf.len() * 2) as u32;
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w(SETTINGS_KEY).as_ptr(), w(name).as_ptr(), RRF_RT_REG_SZ, null_mut(), buf.as_mut_ptr() as *mut c_void, &mut n)
    } == ERROR_SUCCESS;
    let s = String::from_utf16_lossy(&buf[..(n as usize / 2).saturating_sub(1)]);
    (ok && !s.is_empty()).then_some(s)
}

/// Every ~5 s: low battery and finished downloads show beside the crab (held until a fullscreen game ends).
unsafe fn pings() {
    // Moods: a hot CPU (two busy samples in a row) and whether you're in a game.
    if let Some(busy) = CPU.with_borrow_mut(|c| c.sample()) { HOT.set(if busy > 0.85 { HOT.get().saturating_add(1) } else { 0 }) }
    let fg = GetForegroundWindow();
    if fg != BAR.get() && fg != FLY.get() { // keep the outfit while you talk to him
        let mut title = [0u16; 256];
        let n = GetWindowTextW(fg, title.as_mut_ptr(), 256) as usize;
        OUTFIT.set(life::outfit_for(&life::foreground_path(), &String::from_utf16_lossy(&title[..n])));
    }
    let was = OUTFIT.get();
    if let Some(o) = life::outfit_override(&data_path("outfit.txt"), life::unix_now()) { OUTFIT.set(o) } // the agent dressed him
    if OUTFIT.get() != was { animate(&OUTFIT_AT) }
    random_thought(extras::away());
    let away = extras::away();
    let mut ping = PENDING_PING.with_borrow_mut(|p| p.take());
    let mut tap = false;
    for (text, url) in life::take_due(&data_path("reminders.tsv"), life::unix_now()) {
        tap = true;
        notice_away(away, &text);
        ping = Some((text, url));
    }
    for text in life::take_notifications(&data_path("notify")) {
        notice_away(away, &text);
        ping = Some((text, String::new()));
    }
    if let Some((pct, ac)) = extras::battery() {
        let mut armed = BATTERY_ARMED.get();
        if let Some(m) = extras::battery_ping(pct, ac, &mut armed) { ping = Some((m, String::new())) }
        BATTERY_ARMED.set(armed);
    }
    let dl = std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join("Downloads");
    if let Some(m) = DOWNLOADS.with_borrow_mut(|d| d.poll(&dl)) {
        if away { MISSED.with_borrow_mut(|v| v.push(m.clone())) }
        ping = ping.or(Some((m, String::new())));
    }
    // Back at the keyboard: warm the chat now. A cold first turn takes ~12 s, and warming only when the popup
    // opens left the question queued behind the warm-up. warm_up() skips it if a turn ran in the last 5 min.
    if WAS_AWAY.get() && !away && !WORKING.get() { warm_up() }
    // Back at the keyboard: what happened meanwhile, as a finished "agent" you can open.
    if WAS_AWAY.replace(away) && !away {
        let missed = MISSED.with_borrow_mut(std::mem::take);
        if !missed.is_empty() {
            let id = jobs::new_agent("While you were away");
            jobs::with(id, |j| { j.running = false; j.unread = true; j.answer = missed.iter().map(|m| format!("- {m}")).collect::<Vec<_>>().join("\n") });
            layout_edit();
            set_bubble(id, format!("While you were away \u{00B7} {} thing{}", missed.len(), if missed.len() == 1 { "" } else { "s" }), FRAME.get() + 250);
            write_status();
            return;
        }
    }
    if tap { WATCH_UNTIL.set(FRAME.get() + 60); animate(&HOP_AT) } // needs you: the one time he hops on his own
    let Some((p, url)) = ping else { return };
    if fullscreen_busy() || bubble().is_some() && BUBBLE_JOB.get() < CLIP_JOB {
        return PENDING_PING.with_borrow_mut(|x| *x = Some((p, url))); // don't cover a reply or a game
    }
    let icon = if url.is_empty() { "\u{E7E7}" } else { "\u{E787}" }; // bell / calendar
    set_ping(p, url, icon, 20);
    WAVE_UNTIL.set(FRAME.get() + 18);
}

/// Every 12-25 min while you're around and he's idle: a little thought about what you're doing.
unsafe fn random_thought(away: bool) {
    let f = FRAME.get();
    let seed = life::unix_now() as u64 ^ (f as u64).wrapping_mul(2_654_435_761);
    if NEXT_THOUGHT.get() == 0 { NEXT_THOUGHT.set(f + 9000 + (seed % 9000) as u32) } // first one after 12-24 min
    if f < NEXT_THOUGHT.get() { return }
    NEXT_THOUGHT.set(f + 9000 + (seed % 9750) as u32);
    if away || WORKING.get() || bubble().is_some() || fullscreen_busy() || IsWindowVisible(EDIT.get()) != 0 || setting("ThoughtsOff") { return }
    let hour = (life::unix_now() + life::local_offset()).rem_euclid(86_400) / 3600;
    let t = life::thought(OUTFIT.get(), SKY.get(), hour, HOT.get() >= 2, seed >> 7);
    set_ping(t.to_string(), String::new(), "\u{E8F2}", 7);
}

/// While you're away, notices go to your phone too and into the "while you were away" list.
unsafe fn notice_away(away: bool, text: &str) {
    if !away { return }
    MISSED.with_borrow_mut(|v| v.push(text.to_string()));
    if let (false, Some(chat)) = (setting("PhoneOff"), setting_str("TelegramChat")) { extras::send_phone(chat, format!("\u{273B} {text}")) }
}

/// Calendar nudges: 5 minutes before each event in the next 3 hours (needs the calendar's private iCal link).
fn poll_calendar() {
    let Some(url) = setting_str("CalendarIcs").filter(|u| u.starts_with("https://")) else { return };
    std::thread::spawn(move || {
        let Some(ics) = life::fetch(&url) else { return };
        let (now, off, file) = (life::unix_now(), life::local_offset(), data_path("reminders.tsv"));
        for e in life::ics_events(&ics, off, now, now + 3 * 3600) {
            let text = format!("{} at {}", e.title, life::clock_at(e.start, off));
            let due = (e.start - 300).max(now);
            if !life::has_reminder(&file, e.start - 300, &text) && !life::has_reminder(&file, due, &text) {
                life::add_reminder(&file, due, &text, &e.url);
            }
        }
    });
}

fn poll_sky() {
    let bar = BAR.get() as isize;
    std::thread::spawn(move || {
        if let Some(s) = life::fetch_sky() { unsafe { PostMessageW(bar as HWND, WM_SKY, s as usize + 1, 0) }; }
    });
}

fn life_sky(wp: usize) -> Option<life::Sky> {
    use life::Sky::*;
    [Clear, Rain, Snow, Storm, Hot, Cold].get(wp.wrapping_sub(1)).copied()
}

/// Copy something interesting (an error, foreign text, code, a wall of text) and the crab offers to help.
unsafe fn on_clipboard() {
    use windows_sys::Win32::System::DataExchange::*;
    if fullscreen_busy() || IsWindowVisible(EDIT.get()) != 0 || bubble().is_some() && BUBBLE_JOB.get() < CLIP_JOB { return }
    let owner = GetClipboardOwner();
    let mut pid = 0;
    if !owner.is_null() { GetWindowThreadProcessId(owner, &mut pid); }
    if pid == windows_sys::Win32::System::Threading::GetCurrentProcessId() || IsClipboardFormatAvailable(13) == 0 { return }
    if OpenClipboard(BAR.get()) == 0 { return }
    let h = GetClipboardData(13); // CF_UNICODETEXT
    let mut text = String::new();
    if !h.is_null() {
        let p = windows_sys::Win32::System::Memory::GlobalLock(h) as *const u16;
        if !p.is_null() {
            let mut n = 0;
            while n < 20_000 && *p.add(n) != 0 { n += 1 }
            text = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
            windows_sys::Win32::System::Memory::GlobalUnlock(h);
        }
    }
    CloseClipboard();
    let Some((label, question)) = life::clip_action(&text) else { return };
    CLIP_PENDING.with_borrow_mut(|c| *c = Some((question.to_string(), text)));
    set_bubble(CLIP_JOB, label.to_string(), FRAME.get() + 110);
    BUBBLE_ICON.set("\u{E8C8}"); // copy
}

/// For the Telegram side of the agent: what's running and finished here (crab-status.md in its workspace).
fn write_status() {
    let path = std::path::PathBuf::from(std::env::var("USERPROFILE").unwrap_or_default()).join(".openclaw-crab").join("workspace").join("crab-status.md");
    let _ = std::fs::write(path, jobs::status_md(&life::clock_at(life::unix_now(), life::local_offset())));
}

unsafe fn process_name(pid: u32) -> String {
    use windows_sys::Win32::System::Threading::{OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION};
    let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if h.is_null() { return "unknown app".into() }
    let (mut buf, mut n) = ([0u16; 520], 520u32);
    let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut n) != 0;
    CloseHandle(h);
    if !ok { return "unknown app".into() }
    let path = String::from_utf16_lossy(&buf[..n as usize]);
    path.rsplit('\\').next().unwrap_or(&path).to_string()
}

/// The message the agent sees: the question, plus where the user was when they asked.
fn with_context(q: &str, ctx: &str) -> String {
    if ctx.is_empty() { q.to_string() } else { format!("{q}\n\n[taskbar context: the user summoned you from the window \"{ctx}\"]") }
}

fn setting(name: &str) -> bool {
    let (mut v, mut n) = (0u32, 4u32);
    unsafe {
        RegGetValueW(HKEY_CURRENT_USER, w(SETTINGS_KEY).as_ptr(), w(name).as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as *mut c_void, &mut n) == ERROR_SUCCESS
            && v == 1
    }
}

fn set_setting(name: &str, on: bool) {
    let v = on as u32;
    unsafe { RegSetKeyValueW(HKEY_CURRENT_USER, w(SETTINGS_KEY).as_ptr(), w(name).as_ptr(), REG_DWORD, &v as *const u32 as *const c_void, 4) };
}

/// Read the reply aloud with the built-in Windows voice. Text goes over stdin, never on a command line.
fn speak(md_text: &str) {
    let plain: String = md_text.chars().filter(|c| !"*_`#|>".contains(*c)).collect();
    let plain: String = plain.chars().take(600).collect();
    let script = "Add-Type -AssemblyName System.Speech; $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                  $s.Rate = 1; $s.Speak([Console]::In.ReadToEnd())";
    use std::io::Write as _;
    use std::os::windows::process::CommandExt;
    let child = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(std::process::Stdio::piped())
        .spawn();
    if let Ok(mut c) = child {
        if let Some(mut i) = c.stdin.take() { let _ = i.write_all(plain.as_bytes()); }
        std::thread::spawn(move || { let _ = c.wait(); });
    }
}

const CHIP_W: f32 = 96.0;

/// Text box fills the pill, minus room for the attachment chip when there is one.
unsafe fn layout_edit() {
    let mut rc: RECT = zeroed();
    GetClientRect(BAR.get(), &mut rc);
    let p = pill_rect(rc.bottom);
    let chip = if ATTACH.lock().unwrap().is_empty() { 0 } else { px(CHIP_W) };
    let eh = px(20.0);
    SetWindowPos(EDIT.get(), null_mut(), p.left + px(14.0) + chip, (rc.bottom - eh) / 2, p.right - p.left - px(28.0) - chip, eh, SWP_NOZORDER | SWP_NOACTIVATE);
    InvalidateRect(BAR.get(), null(), 0);
}

fn fly_input_rect(rc: RECT) -> RECT {
    RECT { left: px(14.0), top: rc.bottom - px(48.0), right: rc.right - px(14.0), bottom: rc.bottom - px(14.0) }
}

unsafe fn layout_fly_input() {
    let mut rc: RECT = zeroed();
    GetClientRect(FLY.get(), &mut rc);
    let p = fly_input_rect(rc);
    let chip = if ATTACH.lock().unwrap().is_empty() { 0 } else { px(CHIP_W) };
    let eh = px(20.0);
    SetWindowPos(FLY_INPUT.get(), null_mut(), p.left + px(30.0) + chip, (p.top + p.bottom - eh) / 2, p.right - p.left - px(44.0) - chip, eh, SWP_NOZORDER | SWP_NOACTIVATE);
    InvalidateRect(FLY.get(), null(), 0);
}

/// Adds files from a drop or a pasted Explorer copy, then opens the box to ask about them.
unsafe fn attach(drop: HDROP) {
    let n = DragQueryFileW(drop, u32::MAX, null_mut(), 0);
    for i in 0..n {
        let len = DragQueryFileW(drop, i, null_mut(), 0);
        let mut b = vec![0u16; len as usize + 1];
        DragQueryFileW(drop, i, b.as_mut_ptr(), len + 1);
        ATTACH.lock().unwrap().push(String::from_utf16_lossy(&b[..len as usize]));
    }
    if n > 0 && IsWindowVisible(FLY.get()) != 0 {
        layout_fly_input(); // into the open chat's reply box
        take_foreground(FLY.get());
        SetFocus(FLY_INPUT.get());
    } else if n > 0 {
        focus_input();
        layout_edit();
    }
}

/// Ctrl+V in the box: if Explorer put files on the clipboard, attach them instead of pasting text.
unsafe fn paste_files() -> bool {
    const CF_HDROP: u32 = 15;
    use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard};
    if IsClipboardFormatAvailable(CF_HDROP) == 0 || OpenClipboard(BAR.get()) == 0 { return false }
    let h = GetClipboardData(CF_HDROP);
    if !h.is_null() { attach(h as HDROP) }
    CloseClipboard();
    !h.is_null()
}

/// Right-click > Attach files…: the standard Open dialog, multi-select.
unsafe fn pick_files() {
    use windows_sys::Win32::UI::Controls::Dialogs::*;
    let mut buf = vec![0u16; 32 * 1024];
    let mut ofn: OPENFILENAMEW = zeroed();
    ofn.lStructSize = size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = BAR.get();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST;
    if GetOpenFileNameW(&mut ofn) == 0 { return }
    // One file: "C:\dir\a.txt\0\0". Several: "C:\dir\0a.txt\0b.txt\0\0".
    let parts: Vec<String> = buf.split(|&c| c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect();
    let files: Vec<String> = match parts.as_slice() {
        [one] => vec![one.clone()],
        [dir, names @ ..] => names.iter().map(|n| format!("{}\\{n}", dir.trim_end_matches('\\'))).collect(),
        [] => return,
    };
    ATTACH.lock().unwrap().extend(files);
    focus_input();
    layout_edit();
}

/// Starts the offline "Hey Claude" listener (a PowerShell child that prints "wake"). It exits when we do.
fn start_wake_listener(bar: HWND) {
    let Ok(exe) = std::env::current_exe() else { return };
    let script = exe.with_file_name("wake.ps1");
    if std::fs::write(&script, include_str!("wake.ps1")).is_err() { return }
    use std::os::windows::process::CommandExt;
    let child = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .args(["-Parent", &std::process::id().to_string()])
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdout(std::process::Stdio::piped())
        .spawn();
    let Ok(mut child) = child else { return };
    die_with_us(&child);
    let out = child.stdout.take().unwrap();
    let bar = bar as isize;
    std::thread::spawn(move || {
        use std::io::BufRead;
        for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
            // "wake" = heard the phrase; "ask:<question>" = what was said next; "ask:" = nothing.
            let line = line.trim();
            let hear = match line { "hear" => Some(1), "think" => Some(2), "quiet" => Some(0), _ => None };
            if let Some(n) = hear {
                unsafe { PostMessageW(bar as HWND, WM_HEAR, n, 0) };
            } else if line == "wake" {
                unsafe { PostMessageW(bar as HWND, WM_HEAR, 0, 0) };
                unsafe { PostMessageW(bar as HWND, WM_WAKE, 0, 0) };
            } else if let Some((kind, q)) = line.split_once(':').filter(|(k, _)| *k == "ask" || *k == "fill") {
                *WAKE_TEXT.lock().unwrap() = q.trim().to_string();
                // wparam 1 = "fill": heard, but not sure enough to send without the user checking it.
                unsafe { PostMessageW(bar as HWND, WM_WAKE_ASK, (kind == "fill") as usize, 0) };
            }
        }
    });
    *WAKE_CHILD.lock().unwrap() = Some(child);
}

/// Puts `child` (and anything it starts, like whisper) in a job that Windows kills when this process ends,
/// however it ends. Without it, a crash or Task Manager kill left the listener holding the mic.
fn die_with_us(child: &std::process::Child) {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::*;
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() { return }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info as *const _ as *const c_void, size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32);
        AssignProcessToJobObject(job, child.as_raw_handle() as HANDLE);
        // The job handle stays open for our lifetime; when we exit, Windows closes it and kills the listener.
    }
}

fn stop_wake_listener() {
    if let Some(mut c) = WAKE_CHILD.lock().unwrap().take() { let _ = c.kill(); }
}

unsafe fn collapse_input() {
    LISTENING.set(false);
    if !ATTACH.lock().unwrap().is_empty() && !WORKING.get() {
        ATTACH.lock().unwrap().clear(); // Esc/close drops pending attachments too
    }
    layout_edit();
    SetWindowTextW(EDIT.get(), w("").as_ptr());
    ShowWindow(EDIT.get(), SW_HIDE);
    InvalidateRect(BAR.get(), null(), 0);
}

/// Opens the popup on job `id` (0 = main chat, else a background agent) and marks it read.
unsafe fn show_job(id: u64) { show_job_with(id, true) }

/// `activate` false: the window appears without taking the keyboard from what you're doing.
unsafe fn show_job_with(id: u64, activate: bool) {
    let Some(has) = jobs::with(id, |j| { j.unread = false; j.running || !j.answer.is_empty() }) else { return };
    if !has && id != 0 { return } // the main chat can open empty (a new project)
    if VIEW.get() != id { retire_viewed() }
    VIEW.set(id);
    render_answer();
    InvalidateRect(FLY.get(), null(), 0);
    let closing = FLY_CLOSE.take().is_some();
    if IsWindowVisible(FLY.get()) == 0 || closing {
        SetLayeredWindowAttributes(FLY.get(), 0, 0, LWA_ALPHA); // fades and rises (~190 ms)
        ShowWindow(FLY.get(), SW_SHOWNOACTIVATE);
        animate(&FLY_ANIM);
        anim_step();
    }
    if activate { take_foreground(FLY.get()) }
}

unsafe fn show_answer() { show_job(0) }

/// The chat panel stays open (so files can be dragged in from Explorer) until Esc, the Copilot key or the crab.
unsafe fn hide_fly() {
    if FLY_CLOSE.get().is_some() || IsWindowVisible(FLY.get()) == 0 { return }
    FLY_ANIM.set(None);
    animate(&FLY_CLOSE); // fades out, then hides
    FLY_HIDDEN_AT.set(FRAME.get());
    retire_viewed();
}

/// A finished agent's report has been read: its mini crab packs up.
unsafe fn retire_viewed() {
    let id = VIEW.get();
    if id != 0 && jobs::with(id, |j| !j.running && !j.unread).unwrap_or(false) {
        jobs::remove(id);
        VIEW.set(0);
        layout_edit();
    }
}

/// Main crab: a quick reply on the fast model, in the ongoing conversation. If the task is hard, the fast model
/// says so in one line and a background agent (a mini crab) takes it on the strong model, leaving the chat free.
unsafe fn submit(from_popup: bool) {
    let e = if from_popup { FLY_INPUT.get() } else { EDIT.get() };
    let n = GetWindowTextLengthW(e);
    let files = std::mem::take(&mut *ATTACH.lock().unwrap());
    if WORKING.get() && n > 0 && files.is_empty() {
        // Busy: line it up for when this reply ends (a spoken one cuts the reply off instead).
        let mut buf = vec![0u16; n as usize + 1];
        GetWindowTextW(e, buf.as_mut_ptr(), n + 1);
        let q = String::from_utf16_lossy(&buf[..n as usize]);
        SetWindowTextW(e, w("").as_ptr());
        let voiced = VOICED.replace(false);
        set_bubble(0, format!("Up next \u{00B7} {}", gist(&q)), FRAME.get() + 160);
        *QUEUED.lock().unwrap() = Some((q, from_popup, voiced));
        if voiced { interrupt() }
        return;
    }
    if WORKING.get() || (n == 0 && files.is_empty()) {
        *ATTACH.lock().unwrap() = files;
        return;
    }
    VOICE_TURN.store(VOICED.replace(false), Ordering::Relaxed); // typed: text only; "Hey Claude": out loud
    LISTENING.set(false);
    let mut buf = vec![0u16; n as usize + 1];
    GetWindowTextW(e, buf.as_mut_ptr(), n + 1);
    let q = String::from_utf16_lossy(&buf[..n as usize]);
    SetWindowTextW(e, w("").as_ptr());
    voice::stop(); // a new question cuts the crab off mid-sentence
    SPOKEN.set(0);
    // "start a project working on X", "open the X project": opens Crab Studio on it.
    let project_reply = if files.is_empty() { projects::parse(&q).map(|c| project_command(c)) } else { None };
    layout_fly_input(); // drop the attachment chip
    let label = if files.is_empty() { q.clone() } else { format!("{} \u{00B7} {q}", attach_label(&files)) };
    jobs::with(0, |j| {
        j.question = label.clone();
        j.answer.clear();
        j.running = true;
        j.unread = false;
    });
    WORKING.set(true);
    VIEW.set(0);
    // Typed in the chat: the reply streams in there. From the taskbar: "Thinking…" beside the crab, and the
    // popup only opens if the reply turns out longer than one line.
    if from_popup { show_answer() } else { set_bubble(0, THINKING.into(), u32::MAX) }
    collapse_input();
    let ctx = CONTEXT.lock().unwrap().clone();
    let quick = if files.is_empty() { extras::quick(&q) } else { None };
    let wants_screen = files.is_empty() && extras::refers_to_screen(&q);
    let sess = session();
    *LAST_TURN.lock().unwrap() = Some(std::time::Instant::now());
    *LAST_ASK.lock().unwrap() = Some(std::time::Instant::now());
    let clip = std::mem::take(&mut *CLIP_NOTE.lock().unwrap());
    let (now, off) = (life::unix_now(), life::local_offset());
    let reminder = if files.is_empty() { life::parse_reminder(&q, now, off) } else { None };
    let bar = BAR.get() as isize; // HWND isn't Send; the handle itself is fine to post to from any thread
    std::thread::spawn(move || {
        let post = |m, id: u64| unsafe { PostMessageW(bar as HWND, m, id as usize, 0) };
        // Time, date, weather, volume, lock: answered right here, no model round trip.
        let local = project_reply.or_else(|| reminder.map(|(due, what)| {
            life::add_reminder(&data_path("reminders.tsv"), due, &format!("Reminder: {what}"), "");
            format!("Okay, I'll remind you at {}.", life::clock_at(due, off))
        }));
        if let Some(a) = local.or_else(|| quick.and_then(extras::run)) {
            jobs::with(0, |j| j.answer = a);
            finish(0, Ok(()), &label);
            post(WM_ANSWER, 0);
            return;
        }
        let mut files = files;
        if wants_screen { files.extend(extras::snapshot()) } // "what's this error?" sees the window
        let mut msg = with_context(&with_files(&q, &files), &ctx);
        if !clip.is_empty() { msg = format!("{msg}\n\n[the text the user just copied:]\n{clip}") }
        let earlier = if NEW_THREAD.swap(false, Ordering::AcqRel) { jobs::earlier_note() } else { String::new() };
        let notes = earlier + &jobs::notes_for_main();
        let stream_into = |id: u64| {
            move |piece: &str| {
                jobs::with(id, |j| j.answer.push_str(piece));
                if !PART_PENDING.swap(true, Ordering::AcqRel) { post(WM_ANSWER_PART, id); }
            }
        };
        let result = ask::ask(&format!("{notes}{msg}\n\n{FAST_NOTE}{}", if VOICE_TURN.load(Ordering::Relaxed) { VOICE_NOTE } else { "" }), &sess, Some(&chat_model()), true, stream_into(0));
        let answer = jobs::with(0, |j| j.answer.clone()).unwrap_or_default();
        let (line, escalate) = split_marker(&answer);
        let line = line.to_string();
        let recap = jobs::recap();
        finish(0, result, &label);
        post(WM_ANSWER, 0); // the main crab is free again
        if escalate {
            let id = jobs::new_agent(&label);
            post(WM_AGENT, id);
            let task = format!("{recap}{msg}\n\n{}", agent_note(&line));
            let r = ask::ask(&task, &format!("{sess}-agent-{id}"), Some(SMART_MODEL), false, stream_into(id));
            finish(id, r, &label);
            post(WM_ANSWER, id);
        }
        fn finish(id: u64, r: Result<(), String>, label: &str) {
            let answer = jobs::with(id, |j| {
                if let Err(e) = &r {
                    if !j.answer.is_empty() { j.answer.push_str("\n\n") }
                    if e == "stopped" { j.answer.push_str("_(stopped)_") }
                    else { j.answer.push_str(&format!("**Couldn't finish:** {e}")) }
                }
                j.answer = split_marker(&j.answer).0.to_string();
                j.answer.clone()
            });
            if let Some(a) = answer {
                if id == 0 { jobs::remember_exchange(label, &a, 8) } else { jobs::agent_finished(label, &a) }
            }
        }
    });
}

/// Show the viewed job's reply so far in the popup (it re-fits its height as text arrives).
unsafe fn render_answer() {
    PART_PENDING.store(false, Ordering::Release);
    let (shown, last_q) = if VIEW.get() == 0 {
        jobs::transcript()
    } else {
        let (a, running) = jobs::with(VIEW.get(), |j| (j.answer.clone(), j.running)).unwrap_or_default();
        let a = split_marker(&a).0;
        (if a.trim().is_empty() { "*Thinking\u{2026}*".to_string() } else if running { a.to_string() + jobs::WORKING_NOTE } else { a.to_string() }, String::new())
    };
    let shown = shown.as_str();
    let palette = if LIGHT.load(Ordering::Relaxed) {
        [(26, 26, 26), (194, 90, 56), (110, 110, 110), (160, 70, 40)]
    } else {
        [(236, 236, 236), (217, 119, 87), (160, 160, 160), (236, 168, 140)]
    };
    let rtf = md::to_rtf(shown, palette) + "\0"; // pure ASCII, so codepage 0 is safe
    let st = SETTEXTEX { flags: 0, codepage: 0 };
    SendMessageW(FLY_EDIT.get(), EM_SETTEXTEX, &st as *const _ as usize, rtf.as_ptr() as isize);
    SendMessageW(FLY_EDIT.get(), EM_REQUESTRESIZE, 0, 0); // -> EN_REQUESTRESIZE -> fit_fly
    SendMessageW(FLY_EDIT.get(), EM_LINESCROLL, 0, -100_000); // start of the reply
    if !last_q.is_empty() {
        // Chat: scroll to the latest question (its last occurrence in the transcript).
        let needle = w(&last_q.chars().take(24).collect::<String>());
        let (mut from, mut at) = (0, -1);
        loop {
            let mut ft = FINDTEXTEXW { min: from, max: -1, text: needle.as_ptr(), found_min: 0, found_max: 0 };
            let i = SendMessageW(FLY_EDIT.get(), EM_FINDTEXTEXW, 1, &mut ft as *mut _ as isize) as i32; // FR_DOWN
            if i < 0 { break }
            at = i;
            from = i + 1;
        }
        let line = if at < 0 { 100_000 } else { SendMessageW(FLY_EDIT.get(), EM_EXLINEFROMCHAR, 0, at as isize) as isize };
        SendMessageW(FLY_EDIT.get(), EM_LINESCROLL, 0, line);
    }
}

/// More of a reply streamed in. With the popup closed, a short main reply stays beside the crab.
unsafe fn on_part(id: u64) {
    if id == 0 { speak_more(false) } // read it out sentence by sentence as it streams in
    if IsWindowVisible(FLY.get()) != 0 {
        if VIEW.get() == id || id == 0 && VIEW.get() == 0 { return render_answer() }
        return PART_PENDING.store(false, Ordering::Release);
    }
    PART_PENDING.store(false, Ordering::Release);
    if id != 0 { return }
    let a = jobs::with(0, |j| j.answer.clone()).unwrap_or_default();
    if a.trim().is_empty() { return }
    match inline_text(&a).filter(|l| bubble_fits(l)) {
        Some(line) => { BUBBLE.with_borrow_mut(|b| *b = line); BUBBLE_UNTIL.set(u32::MAX); BUBBLE_JOB.set(0) } // live typing
        None => { BUBBLE_UNTIL.set(0); show_job_with(0, false) }
    }
}

/// A job finished (posted with its id; the main reply always posts 0 once its own turn is over).
unsafe fn on_done(id: u64) {
    let viewing = IsWindowVisible(FLY.get()) != 0 && VIEW.get() == id;
    let text = jobs::with(id, |j| {
        j.running = false;
        j.unread = !viewing; // never steal focus for a finished reply: the crab bounces instead
        j.answer.clone()
    });
    if id == 0 { WORKING.set(false) }
    if viewing { render_answer() }
    let short = text.as_deref().and_then(inline_text).filter(|l| bubble_fits(l));
    if !viewing && id == 0 && short.is_some() {
        jobs::with(0, |j| j.unread = false); // read it right there, no bounce needed
        let s = short.unwrap();
        let until = FRAME.get() + read_frames(&s);
        set_bubble(0, s, until);
    } else if !viewing && id == 0 {
        // Too long for a bubble and the window isn't open (you closed it): say so, don't grab focus.
        set_bubble(0, "Reply ready \u{00B7} click or Copilot key".into(), FRAME.get() + 190);
    } else if !viewing {
        set_bubble(id, format!("Agent done \u{00B7} {}", gist(text.as_deref().unwrap_or(""))), FRAME.get() + 210);
    }
    if id != 0 {
        if extras::away() { MISSED.with_borrow_mut(|v| v.push(format!("Agent finished: {}", gist(text.as_deref().unwrap_or(""))))) }
        write_status();
    }
    if id != 0 && !setting("PhoneOff") && extras::away() {
        if let (Some(chat), Some(t)) = (setting_str("TelegramChat"), text.as_deref()) {
            let q = jobs::with(id, |j| j.question.clone()).unwrap_or_default();
            extras::send_phone(chat, format!("\u{273B} Agent finished: {q}\n\n{t}"));
        }
    }
    InvalidateRect(FLY.get(), null(), 0); // drop the progress line
    if id == 0 { WAVE_UNTIL.set(FRAME.get() + 24) }
    if id == 0 {
        if let Some((q, popup, voiced)) = QUEUED.lock().unwrap().take() {
            let e = if popup { FLY_INPUT.get() } else { EDIT.get() };
            SetWindowTextW(e, w(&q).as_ptr());
            VOICED.set(voiced);
            submit(popup);
            return;
        }
    }
    if id == 0 && VOICE_TURN.load(Ordering::Relaxed) && !setting("FollowUpOff") && text.as_deref().is_some_and(|t| !t.contains("_(stopped)_")) {
        FOLLOW.set(1); // once he's done talking, listen for an answer
    }
    if let Some(t) = text.filter(|t| !t.is_empty() && if id == 0 { speaks() } else { SPEAK.load(Ordering::Relaxed) }) {
        if !voice::ready() { speak(&t) } // no neural voice installed: the Windows voice reads it at the end
        else if id == 0 { speak_more(true) }
        else { for s in voice::sentences(&voice::speakable(&gist(&t)), true).0 { voice::say(&s); } }
    }
}

/// Stops the reply in progress (Esc, or "Hey Claude" mid-reply) and the voice with it.
fn interrupt() {
    ask::cancel();
    voice::stop();
}

/// Sends the main reply's newly finished sentences to the voice. `done`: the rest too.
unsafe fn speak_more(done: bool) {
    if !speaks() || !voice::ready() { return }
    let a = jobs::with(0, |j| j.answer.clone()).unwrap_or_default();
    let a = if done { split_marker(&a).0 } else { a.split("[[").next().unwrap_or("") }; // never say the marker
    let sp = voice::speakable(a);
    let from = SPOKEN.get();
    if from >= SPEAK_LIMIT || from > sp.len() || !sp.is_char_boundary(from) { return }
    let (v, used) = voice::sentences(&sp[from..], done);
    SPOKEN.set(from + used);
    for s in v { voice::say(&s); }
}

/// Opens Crab Studio on project `name` (made if new; None = just the window). Starts its server if needed, asks
/// an open Studio window to switch tabs, and opens its native window (--studio) if none is open.
fn open_studio(name: Option<String>) {
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        use std::net::{SocketAddr, TcpStream};
        let dir = data_path("studio");
        let addr = SocketAddr::from(([127, 0, 0, 1], STUDIO_PORT));
        let up = || TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)).is_ok();
        if !up() {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("server.py"), include_str!("studio/server.py"));
            let _ = std::fs::write(dir.join("index.html"), include_str!("studio/index.html"));
            use std::os::windows::process::CommandExt;
            // Not tied to the crab: Studio keeps working if the crab restarts.
            let _ = std::process::Command::new("python").arg("-I").arg(dir.join("server.py")).creation_flags(0x0800_0000).spawn();
            if !(0..50).any(|_| { std::thread::sleep(std::time::Duration::from_millis(100)); up() }) { return }
        }
        let mut clients = 0;
        if let (Some(n), Ok(token)) = (name, std::fs::read_to_string(dir.join("token.txt"))) {
            let body = serde_json::json!({ "name": n }).to_string();
            if let Ok(mut s) = TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(2)) {
                let _ = write!(s, "POST /api/open HTTP/1.0\r\nHost: 127.0.0.1:{STUDIO_PORT}\r\nX-Studio-Token: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", token.trim(), body.len());
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                let json = resp.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
                clients = serde_json::from_str::<serde_json::Value>(json).ok().and_then(|v| v["clients"].as_u64()).unwrap_or(0);
            }
        }
        unsafe {
            let win = FindWindowW(null(), w("Crab Studio").as_ptr());
            if clients == 0 || win.is_null() {
                // Its own native window (studio_window.rs), not a browser.
                if let Ok(me) = std::env::current_exe() { let _ = std::process::Command::new(me).args(["--studio", &format!("http://127.0.0.1:{STUDIO_PORT}/")]).spawn(); }
            } else {
                ShowWindow(win, SW_RESTORE);
                SetForegroundWindow(win);
            }
        }
    });
}

/// Runs a project command from the chat; returns the crab's reply.
fn project_command(c: projects::Cmd) -> String {
    let names = projects::list(&data_path("studio"));
    let listing = || if names.is_empty() { "No projects yet. Say \"start a project working on…\" and I'll open one in Studio.".to_string() }
        else { format!("Your projects: {}.", names.join(", ")) };
    match c {
        projects::Cmd::Start(said) => {
            let name = names.iter().find(|n| projects::slug(n) == projects::slug(&said)).cloned().unwrap_or_else(|| projects::title(&said));
            open_studio(Some(name.clone()));
            format!("Opening **{name}** in Studio: Claude Code with its own folder and memory, so it picks up where you left off.")
        }
        projects::Cmd::Open(said) => match projects::find(&names, &said) {
            Some(name) => { open_studio(Some(name.clone())); format!("Opening **{name}** in Studio.") }
            None => format!("I couldn't find a project called \"{said}\". {}", listing()),
        },
        projects::Cmd::Leave => "Projects live in the Studio window, so this chat is always the main one.".into(),
        projects::Cmd::List => listing(),
    }
}

/// The projects menu (header dropdown and the crab's right-click): 200 opens Studio, 201.. a project, 299 new.
/// Lets native popup menus follow the Windows app theme (dark menus in dark mode) instead of always-white ones.
/// Uses uxtheme's undocumented SetPreferredAppMode (ordinal 135) + FlushMenuThemes (136); harmless if missing.
unsafe fn dark_menus() {
    let ux = LoadLibraryW(w("uxtheme.dll").as_ptr());
    if ux.is_null() { return; }
    if let Some(f) = GetProcAddress(ux, 135 as *const u8) {
        let set: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
        set(1); // AllowDark: follow the system theme
    }
    if let Some(f) = GetProcAddress(ux, 136 as *const u8) {
        let flush: unsafe extern "system" fn() = std::mem::transmute(f);
        flush();
    }
}

unsafe fn project_menu() -> (HMENU, Vec<String>) {
    dark_menus();
    let menu = CreatePopupMenu();
    let names = projects::list(&data_path("studio"));
    AppendMenuW(menu, MF_STRING, 200, w("Open Studio").as_ptr());
    if !names.is_empty() { AppendMenuW(menu, MF_SEPARATOR, 0, null()); }
    for (i, n) in names.iter().take(90).enumerate() {
        AppendMenuW(menu, MF_STRING, 201 + i, w(&n.replace('&', "&&")).as_ptr());
    }
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, 299, w("New project\u{2026}").as_ptr());
    (menu, names)
}

unsafe fn pick_project(cmd: usize, names: &[String]) {
    match cmd {
        200 => open_studio(None),
        201..=298 => if let Some(n) = names.get(cmd - 201) { open_studio(Some(n.clone())) },
        299 => {
            show_answer();
            let t = "start a project working on ";
            SetWindowTextW(FLY_INPUT.get(), w(t).as_ptr());
            SetFocus(FLY_INPUT.get());
            SendMessageW(FLY_INPUT.get(), EM_SETSEL, t.len(), t.len() as isize);
        }
        _ => {}
    }
}

/// The "Clear" button: empties the chat and starts a fresh session, so the model forgets it too.
unsafe fn clear_chat() {
    if WORKING.get() { return }
    voice::stop();
    jobs::swap_history(Vec::new());
    SESSION_ID.lock().unwrap().clear();
    render_answer();
    InvalidateRect(FLY.get(), null(), 0);
}

fn fly_title_rect(rc: RECT) -> RECT { RECT { left: px(34.0), top: px(8.0), right: rc.right - px(84.0), bottom: px(32.0) } }
fn fly_clear_rect(rc: RECT) -> RECT { RECT { left: rc.right - px(76.0), top: px(8.0), right: rc.right - px(14.0), bottom: px(32.0) } }
/// Wraps the input box's wndproc to draw the "Ask Claude…" hint while it's empty (no comctl v6 cue banner).
unsafe extern "system" fn edit_proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_ERASEBKGND {
        // The box is a little taller than a line of text: without this, Windows fills the spare row with the
        // default (white) window colour, a 1 px white line under the text.
        let mut rc: RECT = zeroed();
        GetClientRect(h, &mut rc);
        fill(wp as HDC, rc, theme().pill);
        return 1;
    }
    let r = CallWindowProcW(EDIT_PROC.get(), h, m, wp, lp);
    if m == WM_PAINT && GetWindowTextLengthW(h) == 0 {
        let dc = GetDC(h);
        let mut rc: RECT = zeroed();
        GetClientRect(h, &mut rc);
        rc.left += px(2.0);
        SelectObject(dc, FONT.get());
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, theme().hint);
        let hint = if h == FLY_INPUT.get() { "Reply, or drop/paste files\u{2026}" }
            else if LISTENING.get() { "Listening\u{2026}" } else { "Ask Claude anything\u{2026}" };
        DrawTextW(dc, w(hint).as_ptr(), -1, &mut rc, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
        ReleaseDC(h, dc);
    }
    r
}

/// Shrink/grow the popup to the answer's height (capped), keeping its bottom edge above the taskbar.
unsafe fn fit_fly(content_h: i32) {
    let (fly, fe) = (FLY.get(), FLY_EDIT.get());
    let eh = content_h.clamp(px(24.0), px(FLY_MAX_H) - px(FLY_TOP_PAD) - px(FLY_BOTTOM_PAD));
    let fh = px(FLY_TOP_PAD) + eh + px(FLY_BOTTOM_PAD);
    let mut r: RECT = zeroed();
    GetWindowRect(fly, &mut r);
    SetWindowPos(fly, null_mut(), r.left, FLY_BOTTOM.get() - fh, r.right - r.left, fh, SWP_NOZORDER | SWP_NOACTIVATE);
    let mut er: RECT = zeroed();
    GetClientRect(fe, &mut er);
    SetWindowPos(fe, null_mut(), 0, 0, er.right, eh, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
    layout_fly_input();
}

/// The Copilot key arrives as Win+Shift+F23. Swallow it so the Copilot app doesn't open, and summon the crab.
unsafe extern "system" fn kb_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && (*(lp as *const KBDLLHOOKSTRUCT)).vkCode == VK_F23 as u32 {
        if wp == WM_KEYDOWN as usize || wp == WM_SYSKEYDOWN as usize {
            // Tap an unassigned key so releasing Win doesn't pop the Start menu; it also lets us take foreground.
            let mut tap: [INPUT; 2] = zeroed();
            for (i, inp) in tap.iter_mut().enumerate() {
                inp.r#type = INPUT_KEYBOARD;
                inp.Anonymous.ki.wVk = 0xE8;
                inp.Anonymous.ki.dwFlags = if i == 1 { KEYEVENTF_KEYUP } else { 0 };
            }
            SendInput(2, tap.as_ptr(), size_of::<INPUT>() as i32);
            PostMessageW(BAR.get(), WM_HOTKEY_COPILOT, 0, 0);
        }
        return 1;
    }
    CallNextHookEx(null_mut(), code, wp, lp)
}

/// Start with Windows via the per-user Run key: shows up (and can be disabled) in Task Manager > Startup apps.
unsafe fn register_autostart() {
    let mut path = [0u16; 1024];
    let n = GetModuleFileNameW(null_mut(), path.as_mut_ptr(), path.len() as u32) as usize;
    if n == 0 || n >= path.len() { return }
    let cmd: Vec<u16> = w(&format!("\"{}\"", String::from_utf16_lossy(&path[..n])));
    RegSetKeyValueW(
        HKEY_CURRENT_USER, w("Software\\Microsoft\\Windows\\CurrentVersion\\Run").as_ptr(), w("Claude Crab").as_ptr(),
        REG_SZ, cmd.as_ptr() as *const c_void, (cmd.len() * 2) as u32,
    );
}

unsafe extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let x = (lp & 0xffff) as i16 as i32;
    let on_crab = h == BAR.get() && x < 16 * unit() + px(8.0);
    match m {
        WM_PAINT => { paint(h); 0 }
        WM_ERASEBKGND => 1,
        WM_TIMER if wp == RESTART_TIMER => { restart(); 0 }
        WM_TIMER if wp == ANIM_TIMER => { anim_step(); 0 }
        WM_TIMER if wp == WAKE_TIMER => {
            KillTimer(h, WAKE_TIMER);
            if LISTENING.replace(false) { VOICED.set(true); submit(false) }
            0
        }
        WM_BOOT => {
            let text = std::mem::take(&mut *BOOT_TEXT.lock().unwrap());
            if bubble().is_none() { set_ping(text, String::new(), "\u{E73E}", 4) } // check mark
            0
        }
        WM_HEAR => {
            HEAR.set(wp as u8);
            HEAR_UNTIL.set(FRAME.get() + 160);
            InvalidateRect(BAR.get(), null(), 0);
            0
        }
        WM_SKY => { SKY.set(life_sky(wp)); 0 }
        0x031D /* WM_CLIPBOARDUPDATE */ if h == BAR.get() => { on_clipboard(); 0 }
        WM_WAKE => {
            if fullscreen_busy() { return 0 }
            voice::stop(); // talking over the crab shuts it up
            if !setting("DingOff") { voice::ding() } // "I'm listening"
            ShowWindow(BAR.get(), SW_SHOWNOACTIVATE);
            focus_input();
            LISTENING.set(true); // ears up, even if a reply is still on screen
            InvalidateRect(EDIT.get(), null(), 1); // "Listening…" hint
            WAVE_UNTIL.set(FRAME.get() + 18);
            animate(&HOP_AT);
            0
        }
        WM_WAKE_ASK => {
            let q = std::mem::take(&mut *WAKE_TEXT.lock().unwrap());
            // Only if the user didn't start typing meanwhile (typing clears LISTENING).
            let was_listening = LISTENING.replace(false);
            InvalidateRect(EDIT.get(), null(), 1);
            if was_listening && GetWindowTextLengthW(EDIT.get()) == 0 {
                if q.is_empty() {
                    if GetFocus() != EDIT.get() { collapse_input() }
                } else {
                    SetWindowTextW(EDIT.get(), w(&q).as_ptr());
                    if wp == 1 {
                        focus_input();
                        SendMessageW(EDIT.get(), EM_SETSEL, q.encode_utf16().count(), -1); // caret at the end
                    } else {
                        // Keep listening a moment with the question showing, so you see what he heard; typing cancels.
                        LISTENING.set(true);
                        SetTimer(BAR.get(), WAKE_TIMER, 700, None);
                    }
                }
            }
            0
        }
        WM_COPYDATA if h == BAR.get() => {
            // Explorer's "Ask Claude about this": another copy of us passes the paths over.
            let cd = &*(lp as *const windows_sys::Win32::System::DataExchange::COPYDATASTRUCT);
            if cd.dwData == 0xC1AB && !cd.lpData.is_null() {
                let s = String::from_utf16_lossy(std::slice::from_raw_parts(cd.lpData as *const u16, cd.cbData as usize / 2));
                ATTACH.lock().unwrap().extend(s.lines().filter(|l| std::path::Path::new(l).exists()).map(String::from));
                ShowWindow(BAR.get(), SW_SHOWNOACTIVATE);
                if IsWindowVisible(FLY.get()) != 0 { layout_fly_input(); take_foreground(FLY.get()); SetFocus(FLY_INPUT.get()); }
                else { focus_input(); layout_edit(); }
                if GetForegroundWindow() != BAR.get() && GetForegroundWindow() != FLY.get() {
                    // Windows wouldn't hand us the keyboard: ask beside the crab instead, one click opens the box.
                    ShowWindow(EDIT.get(), SW_HIDE); // not collapse_input: that would drop the file
                    let name = s.lines().last().and_then(|l| std::path::Path::new(l).file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    set_bubble(FILE_JOB, format!("What should I do with {name}?"), FRAME.get() + 250);
                    BUBBLE_ICON.set("\u{E723}");
                }
                WAVE_UNTIL.set(FRAME.get() + 18);
            }
            1
        }
        WM_DROPFILES => {
            attach(wp as HDROP);
            DragFinish(wp as HDROP);
            0
        }
        WM_TIMER => { tick(); 0 }
        // Debounced: these arrive in bursts while monitors are plugged/unplugged.
        WM_DISPLAYCHANGE | WM_DPICHANGED if h == BAR.get() => { SetTimer(h, RESTART_TIMER, 2000, None); 0 }
        _ if m != 0 && m == TASKBAR_CREATED.get() && h == BAR.get() => { SetTimer(h, RESTART_TIMER, 2000, None); 0 }
        WM_ANSWER => { on_done(wp as u64); 0 }
        WM_AGENT => { layout_edit(); 0 } // a mini crab appeared: the pill moves over
        WM_ANSWER_PART => { on_part(wp as u64); 0 }
        WM_HOTKEY_COPILOT => {
            // Toggle the chat: open on the latest reply (an unread agent report first); ask only if there's none.
            ShowWindow(BAR.get(), SW_SHOWNOACTIVATE);
            let fly = FLY.get();
            let has_main = WORKING.get() || jobs::with(0, |j| !j.answer.is_empty()).unwrap_or(false);
            if !(IsWindowVisible(fly) != 0 && GetForegroundWindow() == fly) && IsWindowVisible(EDIT.get()) == 0 { remember_context() }
            if IsWindowVisible(fly) != 0 && GetForegroundWindow() == fly { hide_fly() }
            else if IsWindowVisible(fly) != 0 { take_foreground(fly) }
            else if let Some((id, ..)) = jobs::agents().into_iter().find(|a| a.2) { show_job(id) }
            else if has_main { BUBBLE_UNTIL.set(0); animate(&HOP_AT); show_answer() }
            else { focus_input() }
            WAVE_UNTIL.set(FRAME.get() + 12);
            0
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let (t, dc) = (theme(), wp as HDC);
            SetTextColor(dc, t.text);
            SetBkColor(dc, t.pill);
            PILL_BR.get() as LRESULT
        }
        WM_COMMAND => {
            // Collapse back to just the crab when the empty box loses focus.
            if (wp >> 16) as u32 == EN_KILLFOCUS as u32 && lp as HWND == EDIT.get() && GetWindowTextLengthW(EDIT.get()) == 0
                && ATTACH.lock().unwrap().is_empty() && !LISTENING.get()
            {
                collapse_input();
            }
            0
        }
        WM_MOUSEMOVE if on_crab => {
            let mut rc: RECT = zeroed();
            GetClientRect(h, &mut rc);
            let on_bar = ((lp >> 16) as i16 as i32) > rc.bottom * 3 / 4; // the usage bar under him
            if on_bar && (bubble().is_none() || BUBBLE_JOB.get() == USAGE_JOB) {
                let texts = USAGE.lock().unwrap().as_ref().map(usage_texts);
                if let Some(text) = texts.map(|v| v.iter().find(|t| bubble_fits(t)).unwrap_or(&v[2]).clone()) {
                    if bubble().is_none() { set_bubble(USAGE_JOB, text, FRAME.get() + 25) }
                    else { BUBBLE_UNTIL.set(FRAME.get() + 25) } // stays while you hover, ~2 s after
                    BUBBLE_ICON.set("\u{E9D9}"); // gauge
                }
            } else if WAVE_UNTIL.get() < FRAME.get() { WAVE_UNTIL.set(FRAME.get() + 18) }
            0
        }
        WM_LBUTTONDOWN if h == FLY.get() => {
            let y = ((lp >> 16) as i16) as i32;
            let mut rc: RECT = zeroed();
            GetClientRect(h, &mut rc);
            if VIEW.get() == 0 && y < px(FLY_TOP_PAD) - px(6.0) {
                let (tr, cr) = (fly_title_rect(rc), fly_clear_rect(rc));
                if x >= cr.left { clear_chat() }
                else if x < tr.right {
                    let (menu, names) = project_menu();
                    let mut pt = POINT { x: tr.left, y: tr.bottom };
                    ClientToScreen(h, &mut pt);
                    let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN, pt.x, pt.y, 0, h, null());
                    DestroyMenu(menu);
                    pick_project(cmd as usize, &names);
                }
            }
            0
        }
        WM_LBUTTONDOWN if on_crab => {
            let unread = jobs::with(0, |j| j.unread).unwrap_or(false);
            if IsWindowVisible(FLY.get()) != 0 { hide_fly() } // the crab toggles the chat
            else if bubble().is_some() { open_bubble() }
            else if unread || WORKING.get() { show_answer() }
            else { focus_input() }
            0
        }
        WM_LBUTTONDOWN if h == BAR.get() && mini_at(x).is_some() => {
            let id = mini_at(x).unwrap();
            if IsWindowVisible(FLY.get()) != 0 && VIEW.get() == id { hide_fly() } else { show_job(id) }
            0
        }
        WM_LBUTTONDOWN if h == BAR.get() => { if bubble().is_some() { open_bubble() } else { focus_input() } 0 } // bubble or the pill's rim
        WM_RBUTTONUP if on_crab => {
            let menu = CreatePopupMenu();
            let has_answer = jobs::with(0, |j| !j.answer.is_empty()).unwrap_or(false);
            AppendMenuW(menu, MF_STRING, 1, w("Ask Claude\tCopilot key").as_ptr());
            AppendMenuW(menu, if has_answer { MF_STRING } else { MF_STRING | MF_GRAYED }, 2, w("Show last answer").as_ptr());
            let speaking = SPEAK.load(Ordering::Relaxed);
            AppendMenuW(menu, MF_STRING, 5, w("Attach files\u{2026}").as_ptr());
            let (projects_menu, project_names) = project_menu();
            AppendMenuW(menu, MF_POPUP, projects_menu as usize, w("Projects").as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            let listening = WAKE_CHILD.lock().unwrap().is_some();
            AppendMenuW(menu, if listening { MF_STRING | MF_CHECKED } else { MF_STRING }, 6, w("Listen for \u{201C}Hey Claude\u{201D}").as_ptr());
            AppendMenuW(menu, if speaking { MF_STRING | MF_CHECKED } else { MF_STRING }, 4, w("Speak typed replies too").as_ptr());
            let ding = !setting("DingOff");
            AppendMenuW(menu, if ding { MF_STRING | MF_CHECKED } else { MF_STRING }, 8, w("Ding when it hears \u{201C}Hey Claude\u{201D}").as_ptr());
            let phone = setting_str("TelegramChat").is_some();
            let phone_on = phone && !setting("PhoneOff");
            AppendMenuW(menu, MF_STRING | if phone_on { MF_CHECKED } else { 0 } | if phone { 0 } else { MF_GRAYED }, 7, w("Agent results to phone when away").as_ptr());
            AppendMenuW(menu, MF_SEPARATOR, 0, null());
            if let Some(u) = USAGE.lock().unwrap().as_ref() {
                let line = match &u.back {
                    Some(b) => format!("Claude usage maxed \u{00B7} back {b}"),
                    None => format!("Claude usage: {:.0}% session \u{00B7} {:.0}% week", u.session, u.week),
                };
                AppendMenuW(menu, MF_STRING | MF_GRAYED, 0, w(&line).as_ptr());
            }
            AppendMenuW(menu, MF_STRING, 3, w("Quit").as_ptr());
            let mut pt: POINT = zeroed();
            GetCursorPos(&mut pt);
            SetForegroundWindow(h);
            match TrackPopupMenu(menu, TPM_RETURNCMD | TPM_BOTTOMALIGN, pt.x, pt.y, 0, h, null()) {
                1 => focus_input(),
                2 => show_answer(),
                3 => { QUITTING.set(true); DestroyWindow(h); }
                4 => {
                    SPEAK.store(!speaking, Ordering::Relaxed);
                    set_setting("SpeakReplies", !speaking);
                    if speaking { voice::stop() } else { voice::start(data_path(""), &voice_name()) } // (start: no-op if running)
                }
                8 => set_setting("DingOff", ding),
                c @ 200..=299 => pick_project(c as usize, &project_names),
                5 => pick_files(),
                7 => set_setting("PhoneOff", phone_on),
                6 => {
                    set_setting("WakeWordOff", listening);
                    if listening { stop_wake_listener() } else { start_wake_listener(h) }
                }
                _ => {}
            }
            DestroyMenu(menu);
            0
        }
        WM_NOTIFY if h == FLY.get() => {
            if (*(lp as *const NMHDR)).code == EN_REQUESTRESIZE {
                let rc = (*(lp as *const REQRESIZE)).rc;
                fit_fly(rc.bottom - rc.top);
            }
            0
        }
        WM_ACTIVATE if h == FLY.get() => {
            if (wp & 0xffff) as u32 != WA_INACTIVE as u32 { SetFocus(FLY_INPUT.get()); }
            0
        }
        WM_DESTROY if h == BAR.get() => {
            // Not quitting on purpose: our owner (the taskbar) went away, e.g. Explorer restarted. Come back.
            if !QUITTING.get() { restart_process() }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(h, m, wp, lp),
    }
}

fn system_light_theme() -> bool {
    let (mut v, mut n) = (0u32, 4u32);
    let key = w("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let ok = unsafe {
        RegGetValueW(HKEY_CURRENT_USER, key.as_ptr(), w("SystemUsesLightTheme").as_ptr(), RRF_RT_REG_DWORD, null_mut(), &mut v as *mut u32 as *mut c_void, &mut n)
    };
    ok == ERROR_SUCCESS && v == 1
}

/// "Ask Claude about this" on files and folders (Windows 11: under "Show more options").
fn register_context_menu() {
    use windows_sys::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
    let Ok(exe) = std::env::current_exe() else { return };
    let exe = exe.display().to_string();
    let set = |key: &str, name: Option<&str>, val: &str| unsafe {
        let v = w(val);
        let n = name.map(w);
        RegSetKeyValueW(HKEY_CURRENT_USER, w(key).as_ptr(), n.as_ref().map_or(null(), |n| n.as_ptr()), REG_SZ, v.as_ptr() as *const c_void, (v.len() * 2) as u32);
    };
    for base in ["Software\\Classes\\*\\shell\\ClaudeCrab", "Software\\Classes\\Directory\\shell\\ClaudeCrab"] {
        set(base, None, "Ask Claude about this");
        set(base, Some("Icon"), &exe);
        set(&format!("{base}\\command"), None, &format!("\"{exe}\" --ask \"%1\""));
    }
}

/// Launched by the context menu: hand the path to the running crab and quit.
fn forward_ask(path: &str) {
    let data = w(path);
    let cd = windows_sys::Win32::System::DataExchange::COPYDATASTRUCT { dwData: 0xC1AB, cbData: ((data.len() - 1) * 2) as u32, lpData: data.as_ptr() as *mut c_void };
    unsafe {
        let mut h = FindWindowExW(null_mut(), null_mut(), w("ClaudeCrabBar").as_ptr(), null());
        while !h.is_null() {
            let mut pid = 0;
            GetWindowThreadProcessId(h, &mut pid);
            AllowSetForegroundWindow(pid); // Explorer just gave us the foreground; pass it on
            SendMessageW(h, WM_COPYDATA, 0, &cd as *const _ as LPARAM);
            h = FindWindowExW(null_mut(), h, w("ClaudeCrabBar").as_ptr(), null());
        }
    }
}

/// `--render <file.bmp>`: draws the crab's poses and outfits into one image for the README.
fn render_gallery(path: &str) -> std::io::Result<()> {
    use life::{Outfit, Sky};
    RENDERING.store(true, Ordering::Relaxed);
    let tiles: [(&str, Pose, Outfit, Option<Sky>, bool); 15] = [
        ("Idle", Pose::Idle, Outfit::None, None, false),
        ("Waving hi", Pose::Idle, Outfit::None, None, true),
        ("Working", Pose::Typing, Outfit::None, None, false),
        ("Listening", Pose::Listen, Outfit::None, None, false),
        ("Out of usage", Pose::Watch, Outfit::None, None, false),
        ("Coding", Pose::Idle, Outfit::Coder, None, false),
        ("Music", Pose::Idle, Outfit::Music, None, false),
        ("Videos", Pose::Idle, Outfit::Video, None, false),
        ("Chatting", Pose::Idle, Outfit::Chat, None, false),
        ("Gaming", Pose::Idle, Outfit::Gamer, None, false),
        ("Docs", Pose::Idle, Outfit::Office, None, false),
        ("Design", Pose::Idle, Outfit::Artist, None, false),
        ("December", Pose::Idle, Outfit::Santa, None, false),
        ("Late night", Pose::Idle, Outfit::Nightcap, None, false),
        ("Rainy day", Pose::Idle, Outfit::None, Some(Sky::Rain), false),
    ];
    let (c, tw, th, cols) = (9, 230, 200, 5);
    let (wd, ht) = (tw * cols, th * ((tiles.len() as i32 + cols - 1) / cols));
    unsafe {
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, wd, ht);
        ReleaseDC(null_mut(), screen);
        SelectObject(dc, bmp);
        fill(dc, RECT { left: 0, top: 0, right: wd, bottom: ht }, rgb(24, 24, 28));
        let label = CreateFontW(-18, 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, w("Segoe UI").as_ptr());
        SelectObject(dc, label);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, rgb(200, 200, 208));
        FRAME.set(10); // eyes open
        for (i, (name, pose, outfit, sky, wave)) in tiles.into_iter().enumerate() {
            let (x, y) = ((i as i32 % cols) * tw, (i as i32 / cols) * th);
            fill(dc, RECT { left: x + 8, top: y + 8, right: x + tw - 8, bottom: y + th - 8 }, rgb(36, 36, 42));
            OUTFIT.set(outfit);
            SKY.set(sky);
            let (ox, oy) = (x + (tw - 16 * c) / 2, y + 48);
            draw_crab(dc, ox, oy, c, pose, wave, 0);
            draw_moods(dc, ox, oy, c, pose, wave);
            let mut r = RECT { left: x, top: y + th - 46, right: x + tw, bottom: y + th - 14 };
            DrawTextW(dc, w(name).as_ptr(), -1, &mut r, DT_CENTER | DT_SINGLELINE | DT_VCENTER);
        }
        // 32-bit top-down BMP straight from the bitmap.
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: wd, biHeight: -ht, biPlanes: 1, biBitCount: 32, ..zeroed() };
        let mut px_buf = vec![0u8; (wd * ht * 4) as usize];
        GetDIBits(dc, bmp, 0, ht as u32, px_buf.as_mut_ptr() as *mut c_void, &mut bi, DIB_RGB_COLORS);
        DeleteDC(dc);
        DeleteObject(bmp);
        DeleteObject(label);
        write_bmp(path, wd, ht, &px_buf)
    }
}

/// The README's banner: the crab and a speech bubble, the way he sits on the taskbar.
fn render_hero(path: &str) -> std::io::Result<()> {
    let (wd, ht, c) = (1080, 220, 11);
    unsafe {
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, wd, ht);
        ReleaseDC(null_mut(), screen);
        SelectObject(dc, bmp);
        fill(dc, RECT { left: 0, top: 0, right: wd, bottom: ht }, rgb(24, 24, 28));
        fill(dc, RECT { left: 0, top: ht - 26, right: wd, bottom: ht }, rgb(36, 36, 42)); // the taskbar
        OUTFIT.set(life::Outfit::Coder);
        SKY.set(None);
        FRAME.set(10);
        let (ox, oy) = (40, 60);
        draw_crab(dc, ox, oy, c, Pose::Idle, true, 0);
        draw_moods(dc, ox, oy, c, Pose::Idle, true);
        let pill = RECT { left: 250, top: 70, right: wd - 40, bottom: 150 };
        round_pill(dc, pill, rgb(44, 44, 52), rgb(70, 70, 80));
        let font = CreateFontW(-32, 0, 0, 0, 500, 0, 0, 0, 1, 0, 0, 5, 0, w("Segoe UI").as_ptr());
        SelectObject(dc, font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, ORANGE);
        let mut r = RECT { left: pill.left + 36, ..pill };
        DrawTextW(dc, w("\u{273B}").as_ptr(), -1, &mut r, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
        SetTextColor(dc, rgb(236, 236, 240));
        let mut r = RECT { left: pill.left + 80, ..pill };
        DrawTextW(dc, w("Hey! Press the Copilot key, ask me anything.").as_ptr(), -1, &mut r, DT_SINGLELINE | DT_VCENTER | DT_LEFT);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: wd, biHeight: -ht, biPlanes: 1, biBitCount: 32, ..zeroed() };
        let mut px_buf = vec![0u8; (wd * ht * 4) as usize];
        GetDIBits(dc, bmp, 0, ht as u32, px_buf.as_mut_ptr() as *mut c_void, &mut bi, DIB_RGB_COLORS);
        DeleteDC(dc);
        DeleteObject(bmp);
        DeleteObject(font);
        write_bmp(path, wd, ht, &px_buf)
    }
}

/// The Telegram bot wears what the desktop crab wears: when his outfit changes (at most every 20 minutes, so we
/// don't hammer Telegram), render a portrait and hand it to avatar.ps1, which sets the bot's profile photo.
unsafe fn update_avatar() {
    if setting_str("TelegramChat").is_none() || setting("AvatarOff") { return }
    let now = OUTFIT.get();
    if AVATAR.get().is_some_and(|(o, at)| o == now || at.elapsed().as_secs() < 20 * 60) { return }
    AVATAR.set(Some((now, std::time::Instant::now())));
    let bmp = std::env::temp_dir().join("crab-avatar.bmp");
    let script = data_path("avatar.ps1");
    if render_avatar(&bmp.to_string_lossy()).is_err() || std::fs::write(&script, include_str!("avatar.ps1")).is_err() { return }
    let log = data_path("avatar.log");
    std::thread::spawn(move || {
        use std::os::windows::process::CommandExt;
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script).arg("-Bmp").arg(&bmp)
            .creation_flags(0x0800_0000).output();
        let line = match out {
            Ok(o) => format!("{} {}{}", life::unix_now(), String::from_utf8_lossy(&o.stdout).trim(), String::from_utf8_lossy(&o.stderr).lines().next().unwrap_or("")),
            Err(e) => format!("{} {e}", life::unix_now()),
        };
        let _ = std::fs::write(log, line + "\n");
    });
}

/// 512x512 portrait of the crab as he looks right now (outfit, weather, time of day) for the Telegram bot.
fn render_avatar(path: &str) -> std::io::Result<()> {
    let (wd, ht, c) = (512, 512, 22);
    unsafe {
        let screen = GetDC(null_mut());
        let dc = CreateCompatibleDC(screen);
        let bmp = CreateCompatibleBitmap(screen, wd, ht);
        ReleaseDC(null_mut(), screen);
        SelectObject(dc, bmp);
        let night = late_night();
        fill(dc, RECT { left: 0, top: 0, right: wd, bottom: ht }, if night { rgb(20, 22, 38) } else { rgb(36, 36, 44) });
        // A soft orange glow behind him (Telegram crops to a circle, so keep him central).
        for (r, col) in [(200, rgb(52, 40, 40)), (160, rgb(66, 46, 42)), (120, rgb(82, 52, 44))] {
            let br = CreateSolidBrush(col);
            let pen = CreatePen(PS_SOLID, 1, col);
            let (ob, op) = (SelectObject(dc, br), SelectObject(dc, pen));
            Ellipse(dc, wd / 2 - r, ht / 2 - r + 20, wd / 2 + r, ht / 2 + r + 20);
            SelectObject(dc, ob); SelectObject(dc, op); DeleteObject(br); DeleteObject(pen);
        }
        let (ox, oy) = ((wd - 16 * c) / 2, (ht - 11 * c) / 2 + 30);
        draw_crab(dc, ox, oy, c, Pose::Idle, false, 0);
        draw_moods(dc, ox, oy, c, Pose::Idle, false);
        let mut bi: BITMAPINFO = zeroed();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: 40, biWidth: wd, biHeight: -ht, biPlanes: 1, biBitCount: 32, ..zeroed() };
        let mut px_buf = vec![0u8; (wd * ht * 4) as usize];
        GetDIBits(dc, bmp, 0, ht as u32, px_buf.as_mut_ptr() as *mut c_void, &mut bi, DIB_RGB_COLORS);
        DeleteDC(dc);
        DeleteObject(bmp);
        write_bmp(path, wd, ht, &px_buf)
    }
}

fn write_bmp(path: &str, wd: i32, ht: i32, px_buf: &[u8]) -> std::io::Result<()> {
    let mut f = Vec::with_capacity(54 + px_buf.len());
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&(54 + px_buf.len() as u32).to_le_bytes());
    f.extend_from_slice(&0u32.to_le_bytes());
    f.extend_from_slice(&54u32.to_le_bytes());
    for v in [40i32, wd, -ht] { f.extend_from_slice(&v.to_le_bytes()) }
    f.extend_from_slice(&1u16.to_le_bytes());
    f.extend_from_slice(&32u16.to_le_bytes());
    f.extend_from_slice(&[0u8; 24]);
    f.extend_from_slice(px_buf);
    std::fs::write(path, f)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).is_some_and(|a| a == "--render") {
        if let (Some(g), Some(h)) = (args.get(2), args.get(3)) { let _ = render_gallery(g).and_then(|_| render_hero(h)); }
        return;
    }
    if args.get(1).is_some_and(|a| a == "--avatar") {
        if let Some(p) = args.get(2) { let _ = render_avatar(p); } // preview the Telegram photo
        return;
    }
    if args.get(1).is_some_and(|a| a == "--studio") {
        studio_window::run(args.get(2).map(String::as_str).unwrap_or("http://127.0.0.1:43217/"));
        return;
    }
    if args.get(1).is_some_and(|a| a == "--ask") {
        if let Some(p) = args.get(2) { forward_ask(p) }
        return;
    }
    unsafe {
        // One crab only: a second copy would stack on top and fight over the Copilot key.
        // Read GetLastError right after the call: touching a thread_local first can reset it.
        let name = w("Local\\ClaudeCrabTaskbar");
        let lock = || { let h = CreateMutexW(null(), 1, name.as_ptr()); (h, GetLastError() == ERROR_ALREADY_EXISTS) };
        let (mut h, mut taken) = lock();
        if taken {
            // A restart() may still be tearing down the old copy: give it a moment before giving up.
            CloseHandle(h);
            std::thread::sleep(std::time::Duration::from_secs(3));
            (h, taken) = lock();
            if taken { return }
        }
        INSTANCE_LOCK.set(h);
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        SCALE.set(GetDpiForSystem() as f32 / 96.0);
        LIGHT.store(system_light_theme(), Ordering::Relaxed);
        SPEAK.store(setting("SpeakReplies"), Ordering::Relaxed);
        // The voice loads while the crab boots: "Hey Claude" questions are always answered out loud.
        if SPEAK.load(Ordering::Relaxed) || !setting("WakeWordOff") { voice::start(data_path(""), &voice_name()) }
        let t = theme();
        PILL_BR.set(CreateSolidBrush(t.pill));
        let face = w("Segoe UI Variable Text");
        FONT.set(CreateFontW(-px(14.0), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()));
        SMALL.set(CreateFontW(-px(12.0), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()));
        BOLD.set(CreateFontW(-px(15.0), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()));

        register_autostart();

        // Anchor to the primary taskbar (at login it may not exist yet: wait up to ~15s); else the bottom of the screen.
        let mut tb: RECT = zeroed();
        let mut tray = null_mut();
        for _ in 0..60 {
            tray = FindWindowW(w("Shell_TrayWnd").as_ptr(), null());
            if !tray.is_null() { break }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        if tray.is_null() || GetWindowRect(tray, &mut tb) == 0 {
            let (sw, sh) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
            tb = RECT { left: 0, top: sh - px(48.0), right: sw, bottom: sh };
        }
        // shortcut: assumes a bottom taskbar (Win11 default); a top/side or auto-hide taskbar needs SHAppBarMessage.
        let bar_h = tb.bottom - tb.top;

        let inst = GetModuleHandleW(null());
        let class = w("ClaudeCrabBar");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            lpszClassName: class.as_ptr(),
            ..zeroed()
        };
        RegisterClassW(&wc);

        let pill = pill_rect(bar_h);
        let bar = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW, class.as_ptr(), w("Claude").as_ptr(), WS_POPUP | WS_CLIPCHILDREN,
            // Room for the pill to slide right past up to MAX_MINIS mini crabs (unused space is see-through).
            // Owned by the taskbar: Windows keeps owned windows above their owner, so clicking the taskbar
            // can't cover the crab (it used to vanish until the next topmost refresh).
            tb.left + px(8.0), tb.top, pill.right + px(4.0) + MAX_MINIS * (16 * mini_unit() + px(2.0)), bar_h, tray, null_mut(), inst, null(),
        );
        SetLayeredWindowAttributes(bar, KEY, 0, LWA_COLORKEY);
        BAR.set(bar);

        let eh = px(20.0);
        let edit = CreateWindowExW(
            0, w("EDIT").as_ptr(), w("").as_ptr(), WS_CHILD | ES_AUTOHSCROLL as u32,
            pill.left + px(14.0), (bar_h - eh) / 2, pill.right - pill.left - px(28.0), eh, bar, null_mut(), inst, null(),
        );
        SendMessageW(edit, WM_SETFONT, FONT.get() as usize, 0);
        EDIT_PROC.set(std::mem::transmute::<isize, WNDPROC>(SetWindowLongPtrW(edit, GWLP_WNDPROC, edit_proc as *const () as isize)));
        EDIT.set(edit);

        let (fw, fh) = (px(FLY_W), px(FLY_MAX_H));
        FLY_BOTTOM.set(tb.top - px(12.0));
        let fly = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOOLWINDOW, class.as_ptr(), w("Claude").as_ptr(), WS_POPUP | WS_CLIPCHILDREN,
            tb.left + px(8.0), FLY_BOTTOM.get() - fh, fw, fh, null_mut(), null_mut(), inst, null(),
        );
        let dark: BOOL = (!LIGHT.load(Ordering::Relaxed)) as BOOL;
        DwmSetWindowAttribute(fly, DWMWA_USE_IMMERSIVE_DARK_MODE as _, &dark as *const _ as *const c_void, size_of::<BOOL>() as u32);
        let round = DWMWCP_ROUND;
        DwmSetWindowAttribute(fly, DWMWA_WINDOW_CORNER_PREFERENCE as _, &round as *const _ as *const c_void, size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32);
        FLY.set(fly);
        // RichEdit renders the markdown (as RTF). No WS_VSCROLL: without a comctl v6 manifest it'd be a
        // Win95 scrollbar. Wheel/arrow keys scroll instead.
        LoadLibraryW(w("Msftedit.dll").as_ptr());
        let fe = CreateWindowExW(
            0, w("RICHEDIT50W").as_ptr(), w("").as_ptr(), WS_CHILD | WS_VISIBLE | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
            px(18.0), px(FLY_TOP_PAD), fw - px(34.0), fh - px(FLY_TOP_PAD) - px(FLY_BOTTOM_PAD), fly, null_mut(), inst, null(),
        );
        SendMessageW(fe, EM_SETBKGNDCOLOR, 0, t.panel as isize);
        SendMessageW(fe, EM_SETEVENTMASK, 0, ENM_REQUESTRESIZE);
        FLY_EDIT.set(fe);
        let fi = CreateWindowExW(0, w("EDIT").as_ptr(), w("").as_ptr(), WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL as u32, 0, 0, 10, 10, fly, null_mut(), inst, null());
        SendMessageW(fi, WM_SETFONT, FONT.get() as usize, 0);
        SetWindowLongPtrW(fi, GWLP_WNDPROC, edit_proc as *const () as isize);
        FLY_INPUT.set(fi);
        layout_fly_input();
        DragAcceptFiles(fly, 1);
        SetLayeredWindowAttributes(fly, 0, FLY_ALPHA, LWA_ALPHA);

        SetTimer(bar, 1, TICK_MS, None);
        ShowWindow(bar, SW_SHOWNOACTIVATE);
        install_hook();
        DragAcceptFiles(bar, 1);
        if !setting("WakeWordOff") { start_wake_listener(bar) }
        start_usage_poller();
        warm_up(); // the session's first turn is the slow one
        windows_sys::Win32::System::DataExchange::AddClipboardFormatListener(bar);
        let _ = std::fs::create_dir_all(data_path("notify"));
        BOOT_AT.set(Some(std::time::Instant::now())); // the crab assembles itself...
        SetTimer(bar, ANIM_TIMER, 15, None);
        boot_check(bar as isize); // ...then reports in
        poll_sky();
        write_status();
        register_context_menu();
        TASKBAR_CREATED.set(RegisterWindowMessageW(w("TaskbarCreated").as_ptr())); // Explorer restarted

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            let (hw, key) = (msg.hwnd, msg.wParam);
            if msg.message == WM_KEYDOWN && (hw == edit || hw == fi) && key == 0x56 && GetKeyState(VK_CONTROL as i32) < 0 && paste_files() {
                continue;
            }
            // Typing after "Hey Claude" means the user took over: the spoken question is ignored.
            if msg.message == WM_KEYDOWN && hw == edit && key != VK_RETURN as usize && LISTENING.replace(false) {
                InvalidateRect(edit, null(), 1);
                end_follow_up();
            }
            if msg.message == WM_KEYDOWN && (hw == edit || hw == fi) && key == VK_RETURN as usize {
                // Mid-reply, Enter queues the message; Ctrl+Enter stops the reply and sends it now.
                let cut = WORKING.get() && GetKeyState(VK_CONTROL as i32) < 0;
                submit(hw == fi);
                if cut { interrupt() }
                continue;
            }
            if msg.message == WM_KEYDOWN && key == VK_ESCAPE as usize && (hw == edit || hw == fe || hw == fi) {
                // First Esc stops a reply that's still coming (and the talking); the next one closes.
                if WORKING.get() { interrupt(); continue }
                voice::stop();
                if hw == edit { collapse_input() } else { hide_fly() }
                continue;
            }
            if msg.message == WM_MOUSEWHEEL && (hw == fe || hw == fi) {
                let notches = ((key >> 16) as u16 as i16) as isize / WHEEL_DELTA as isize;
                SendMessageW(fe, EM_LINESCROLL, 0, -notches * 3);
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{attach_label, gist, inline_text, parse_usage, segment, split_marker, with_context, with_files};

    #[test]
    fn only_short_single_line_replies_go_inline() {
        assert_eq!(inline_text("On it, **sent** to an agent. [[escalate]]").as_deref(), Some("On it, sent to an agent."));
        assert_eq!(inline_text("  It's 71\u{00B0}F and sunny. "), Some("It's 71\u{00B0}F and sunny.".into()));
        assert_eq!(inline_text("line one\nline two"), None);
        assert_eq!(inline_text(&"x".repeat(161)), None);
        assert_eq!(inline_text("| a | b |"), None);
        assert_eq!(inline_text("   "), None);
        assert_eq!(gist("\n## Found 3 files\nmore"), " Found 3 files");
    }

    #[test]
    fn usage_line_parses_with_and_without_reset() {
        let u = parse_usage("80|16||9:40 PM|Wed 3:00 PM\r\n").unwrap();
        assert_eq!((u.session, u.week, u.back.as_deref()), (80.0, 16.0, None));
        assert_eq!(super::usage_texts(&u)[0], "Session 80% \u{21BB} 9:40 PM \u{00B7} Week 16% \u{21BB} Wed 3:00 PM");
        assert_eq!(parse_usage("100|40|7:10 PM||").unwrap().back.as_deref(), Some("7:10 PM"));
        assert_eq!(parse_usage(""), None);
        assert_eq!(parse_usage("oops"), None);
    }

    #[test]
    fn escalation_marker_is_hidden_while_streaming() {
        assert_eq!(split_marker("On it."), ("On it.", false));
        assert_eq!(split_marker("Digging in. [[esc"), ("Digging in. ", false));
        assert_eq!(split_marker("Digging in. [[escalate]]"), ("Digging in.", true));
        assert_eq!(split_marker("a [b] c"), ("a [b] c", false));
    }

    #[test]
    fn files_are_listed_for_the_agent() {
        let f = vec!["C:\\x\\a.pdf".to_string()];
        assert_eq!(attach_label(&f), "a.pdf");
        assert_eq!(attach_label(&[f[0].clone(), f[0].clone()]), "2 files");
        assert!(with_files("", &f).starts_with("Take a look") && with_files("sum", &f).contains("C:\\x\\a.pdf"));
        assert_eq!(with_files("hi", &[]), "hi");
    }

    #[test]
    fn context_is_appended_only_when_known() {
        assert_eq!(with_context("hi", ""), "hi");
        let m = with_context("summarize this", "README.md - Notepad (notepad.exe)");
        assert!(m.starts_with("summarize this\n\n[taskbar context:") && m.contains("notepad.exe"));
    }

    #[test]
    fn progress_segment_stays_on_track_and_moves() {
        let len = 200;
        let mut seen_full = false;
        for f in 0..1000 {
            let (a, b) = segment(f, len);
            assert!(0 <= a && a <= b && b <= len, "frame {f}: {a}..{b}");
            seen_full |= b - a == len / 3;
        }
        assert!(seen_full);
        assert_ne!(segment(5, len), segment(6, len));
    }
}
