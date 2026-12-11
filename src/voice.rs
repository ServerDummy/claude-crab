//! The crab's voice: Kokoro (or Piper), offline neural TTS kept running so each sentence comes back in about a
//! second, played in order while the reply is still streaming. Falls back to the built-in Windows voice. Also the "I'm listening" ding.

use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use windows_sys::Win32::Media::Audio::{PlaySoundW, SND_FILENAME, SND_MEMORY, SND_NODEFAULT, SND_SYNC};

enum Item { Wav(PathBuf), Ding }

static GEN: AtomicU64 = AtomicU64::new(0); // bumped by stop(): anything queued before is dropped
static PIPER: Mutex<Option<(ChildStdin, VecDeque<u64>)>> = Mutex::new(None); // stdin + generation of each line in flight
static PLAYER: OnceLock<Sender<(u64, Item)>> = OnceLock::new();
static OUTSTANDING: AtomicU64 = AtomicU64::new(0); // sentences sent to the voice and not yet played (or skipped)

/// Nothing being said or waiting to be said.
pub fn idle() -> bool { OUTSTANDING.load(Ordering::Acquire) == 0 }

fn player() -> &'static Sender<(u64, Item)> {
    PLAYER.get_or_init(|| {
        let (tx, rx) = channel::<(u64, Item)>();
        std::thread::spawn(move || {
            for (gen, item) in rx {
                let live = gen == GEN.load(Ordering::Acquire);
                match item {
                    Item::Wav(p) => {
                        if live {
                            let wp: Vec<u16> = p.as_os_str().encode_wide_z();
                            unsafe { PlaySoundW(wp.as_ptr(), std::ptr::null_mut(), SND_FILENAME | SND_SYNC | SND_NODEFAULT) };
                        }
                        let _ = std::fs::remove_file(p);
                        let _ = OUTSTANDING.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1));
                    }
                    Item::Ding if live => unsafe {
                        PlaySoundW(ding_wav().as_ptr() as *const u16, std::ptr::null_mut(), SND_MEMORY | SND_SYNC | SND_NODEFAULT);
                    },
                    Item::Ding => {}
                }
            }
        });
        tx
    })
}

trait WideZ { fn encode_wide_z(&self) -> Vec<u16>; }
impl WideZ for std::ffi::OsStr {
    fn encode_wide_z(&self) -> Vec<u16> { use std::os::windows::ffi::OsStrExt; self.encode_wide().chain(Some(0)).collect() }
}

/// Starts the voice: Kokoro (kokoro\ next to the exe, most natural) if installed, else Piper (piper\).
/// Loading takes a few seconds, so this runs at startup, before the first reply. `voice`: a Kokoro voice name.
pub fn start(app_dir: PathBuf, voice: &str) {
    if PIPER.lock().unwrap().is_some() { return }
    let out = std::env::temp_dir().join("crab-voice");
    let _ = std::fs::create_dir_all(&out);
    let (k, p) = (app_dir.join("kokoro"), app_dir.join("piper"));
    let c = app_dir.join("chatterbox");
    let mut cmd = if c.join("venv\\Scripts\\python.exe").exists() && c.join("ready").exists() && k.join("kokoro-v1.0.int8.onnx").exists() {
        // Expressive voice on the GPU when plugged in, Kokoro on the CPU otherwise (voice_tts.py decides per sentence).
        let script = c.join("voice_tts.py");
        if std::fs::write(&script, include_str!("voice_tts.py")).is_err() && !script.exists() { return }
        let mut cmd = Command::new(c.join("venv\\Scripts\\python.exe"));
        cmd.arg("-I").arg(&script).arg(k.join("kokoro-v1.0.int8.onnx")).arg(k.join("voices-v1.0.bin")).arg(&out).arg(voice);
        cmd
    } else if k.join("venv\\Scripts\\python.exe").exists() && k.join("kokoro-v1.0.int8.onnx").exists() {
        let script = k.join("kokoro_tts.py");
        if std::fs::write(&script, include_str!("kokoro_tts.py")).is_err() && !script.exists() { return }
        let mut c = Command::new(k.join("venv\\Scripts\\python.exe"));
        c.arg("-I").arg(&script).arg(k.join("kokoro-v1.0.int8.onnx")).arg(k.join("voices-v1.0.bin")).arg(&out).arg(voice);
        c
    } else if p.join("piper.exe").exists() && p.join("en_US-lessac-medium.onnx").exists() {
        let mut c = Command::new(p.join("piper.exe"));
        c.arg("--model").arg(p.join("en_US-lessac-medium.onnx")).arg("--output_dir").arg(&out).arg("--quiet")
            .args(["--length_scale", "0.92", "--sentence_silence", "0.12"]); // a touch quicker, less dead air
        c
    } else {
        return;
    };
    let child = cmd
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return };
    crate::die_with_us(&child);
    let stdout = child.stdout.take().unwrap();
    *PIPER.lock().unwrap() = Some((child.stdin.take().unwrap(), VecDeque::new()));
    std::thread::spawn(move || {
        // Piper prints each finished wav's path, in the order the lines went in.
        for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
            let gen = PIPER.lock().unwrap().as_mut().and_then(|p| p.1.pop_front()).unwrap_or(u64::MAX);
            let _ = player().send((gen, Item::Wav(PathBuf::from(line.trim()))));
        }
        *PIPER.lock().unwrap() = None; // Piper died: fall back to the Windows voice
    });
}

/// True if the neural voice is up (otherwise the caller uses the Windows voice).
pub fn ready() -> bool { PIPER.lock().unwrap().is_some() }

/// Queue one sentence. Returns false if Piper isn't running.
pub fn say(sentence: &str) -> bool {
    let text = sentence.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().all(|c| !c.is_alphanumeric()) { return true }
    let mut g = PIPER.lock().unwrap();
    let Some((stdin, gens)) = g.as_mut() else { return false };
    gens.push_back(GEN.load(Ordering::Acquire));
    if writeln!(stdin, "{text}").and_then(|_| stdin.flush()).is_err() {
        gens.pop_back();
        return false;
    }
    OUTSTANDING.fetch_add(1, Ordering::AcqRel);
    true
}

/// Stop talking now (a new question, or "Hey Claude" again). Already-queued audio is skipped.
pub fn stop() {
    GEN.fetch_add(1, Ordering::AcqRel);
    unsafe { PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0) };
}

/// The "I'm listening" ding (call after stop(), so it isn't stuck behind old speech).
pub fn ding() { let _ = player().send((GEN.load(Ordering::Acquire), Item::Ding)); }

/// A soft two-note chime (E6 then B6, bell-like decay), built once as an in-memory WAV.
fn ding_wav() -> &'static [u8] {
    static W: OnceLock<Vec<u8>> = OnceLock::new();
    W.get_or_init(|| {
        let rate = 22050u32;
        let n = (rate as f32 * 0.42) as usize;
        let tone = |f: f32, t: f32| (2.0 * std::f32::consts::PI * f * t).sin() + 0.25 * (4.0 * std::f32::consts::PI * f * t).sin();
        let samples: Vec<i16> = (0..n).map(|i| {
            let t = i as f32 / rate as f32;
            let attack = (t / 0.004).min(1.0);
            let a = tone(1318.5, t) * (-t * 9.0).exp();
            let t2 = (t - 0.09).max(0.0);
            let b = if t >= 0.09 { tone(1975.5, t2) * (-t2 * 8.0).exp() * (t2 / 0.004).min(1.0) } else { 0.0 };
            ((a + b) * attack * 0.16 * 32767.0) as i16
        }).collect();
        let data = samples.len() as u32 * 2;
        let mut v = Vec::with_capacity(44 + data as usize);
        v.extend(b"RIFF"); v.extend((36 + data).to_le_bytes()); v.extend(b"WAVEfmt ");
        v.extend(16u32.to_le_bytes()); v.extend(1u16.to_le_bytes()); v.extend(1u16.to_le_bytes());
        v.extend(rate.to_le_bytes()); v.extend((rate * 2).to_le_bytes()); v.extend(2u16.to_le_bytes()); v.extend(16u16.to_le_bytes());
        v.extend(b"data"); v.extend(data.to_le_bytes());
        for s in samples { v.extend(s.to_le_bytes()) }
        v
    })
}

/// Markdown reply -> what's worth saying out loud: no code blocks, tables, URLs or formatting marks.
/// Sound tags the expressive voice can perform.
pub const TAGS: [&str; 4] = ["laugh", "chuckle", "sigh", "gasp"];

pub fn speakable(md: &str) -> String {
    let mut out = String::new();
    let mut in_code = false;
    for line in md.lines() {
        let t = line.trim_start();
        if t.starts_with("```") { in_code = !in_code; continue }
        if in_code || t.starts_with('|') { continue }
        let t = t.trim_start_matches(|c: char| c == '#' || c == '>' || c == '-' || c == '*' && t.starts_with("* ")).trim_start();
        let mut s = String::new();
        let mut rest = t;
        // [text](url) -> text
        while let Some(i) = rest.find("](") {
            let Some(open) = rest[..i].rfind('[') else { break };
            let Some(close) = rest[i..].find(')') else { break };
            s.push_str(&rest[..open]);
            s.push_str(&rest[open + 1..i]);
            rest = &rest[i + close + 1..];
        }
        s.push_str(rest);
        let words: Vec<&str> = s.split_whitespace().filter(|w| !w.starts_with("http://") && !w.starts_with("https://")).collect();
        // Keep the voice's sound tags ([laugh], [chuckle], [sigh]): the TTS helper plays or drops them.
        let mut s = words.join(" ");
        for t in TAGS { s = s.replace(&format!("[{t}]"), &format!("\u{1}{t}\u{2}")) }
        let s: String = s.chars().filter(|c| !"*_`#|[]".contains(*c)).map(|c| match c { '\u{1}' => '[', '\u{2}' => ']', c => c }).collect();
        if !s.is_empty() { out.push_str(&s); out.push('\n') }
    }
    // An unfinished last line (still streaming) mustn't look finished to sentences().
    if !md.ends_with('\n') && out.ends_with('\n') { out.pop(); }
    out
}

/// Splits off the complete sentences at the start of `text`: (sentences, bytes consumed). With `all`, the
/// unfinished tail counts too (the reply is done).
pub fn sentences(text: &str, all: bool) -> (Vec<String>, usize) {
    let (mut v, mut start) = (Vec::new(), 0);
    let b = text.as_bytes();
    for (i, c) in text.char_indices() {
        let next_ws = b.get(i + 1).is_some_and(|n| n.is_ascii_whitespace());
        if c == '\n' || (matches!(c, '.' | '!' | '?' | ':' | ';') && next_ws) {
            let s = text[start..=i].trim();
            if !s.is_empty() { v.push(s.to_string()) }
            start = i + c.len_utf8();
        }
    }
    if all && !text[start..].trim().is_empty() { v.push(text[start..].trim().to_string()); start = text.len() }
    (v, start)
}

#[cfg(test)]
mod tests {
    #[test]
    fn keeps_sound_tags() {
        assert_eq!(speakable("ha [laugh] **ok** [x](http://a)\n"), "ha [laugh] ok x\n");
    }

    use super::*;

    #[test]
    fn splits_finished_sentences_only() {
        let (v, used) = sentences("Hi there. How are", false);
        assert_eq!(v, ["Hi there."]);
        assert_eq!(&"Hi there. How are"[used..], " How are");
        assert_eq!(sentences("Hi there. How are", true).0, ["Hi there.", "How are"]);
        assert_eq!(sentences("Version 2.5 is out", false).0.len(), 0); // no space after the dot
    }

    #[test]
    fn strips_markdown_for_speech() {
        let s = speakable("## Done\n**Bold** and [the docs](https://x.y) here https://a.b\n```\ncode()\n```\n| a | b |\n- item");
        assert_eq!(s, "Done\nBold and the docs here\nitem");
        assert_eq!(speakable("Still typ"), "Still typ"); // no newline: not a finished line yet
    }

    #[test]
    fn ding_is_a_valid_wav() {
        let w = ding_wav();
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(w[4..8].try_into().unwrap()) as usize, w.len() - 8);
    }
}
