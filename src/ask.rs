//! Sends a question to the local OpenClaw agent (profile "crab", running as this user) through its gateway's
//! OpenAI-compatible HTTP endpoint, streaming the reply as it's written. Falls back to plain `claude -p` if
//! OpenClaw isn't set up. The question travels in a JSON body / stdin, never on a command line.

use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// The main chat's open reply stream, so Esc / Ctrl+Enter can cut it off.
static MAIN: std::sync::Mutex<Option<TcpStream>> = std::sync::Mutex::new(None);
static CANCELLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Stops the main chat's reply now: the socket closes, so the read in ask() ends at once.
pub fn cancel() {
    if let Some(s) = MAIN.lock().unwrap().take() {
        CANCELLED.store(true, std::sync::atomic::Ordering::Release);
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}
const AGENT_MODEL: &str = "openclaw/crab";
/// Long enough for real multi-step tasks on the PC, short enough that the crab isn't stuck "thinking" forever.
const TIMEOUT: Duration = Duration::from_secs(300);
/// Hard cap on one reply, even if the gateway keeps the stream open with keep-alives but never finishes.
const MAX_TURN: Duration = Duration::from_secs(900);

fn home() -> PathBuf { std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_else(|| ".".into()) }

/// (port, token) from the crab profile's config, or None if OpenClaw isn't set up.
pub fn gateway() -> Option<(u16, String)> {
    let cfg: serde_json::Value = serde_json::from_slice(&std::fs::read(home().join(".openclaw-crab\\openclaw.json")).ok()?).ok()?;
    let g = &cfg["gateway"];
    Some((g["port"].as_u64()? as u16, g["auth"]["token"].as_str()?.to_string()))
}

fn addr(port: u16) -> SocketAddr { SocketAddr::from(([127, 0, 0, 1], port)) }
pub fn gateway_up(port: u16) -> bool { TcpStream::connect_timeout(&addr(port), Duration::from_millis(500)).is_ok() }

/// Asks the agent; `on_text` gets each piece of the reply as it streams in. Returns Err(message) on failure.
/// `session` keeps one conversation going, so follow-up questions have context.
/// `model` overrides the agent's model for this turn (same conversation), e.g. a fast model for first replies.
/// `cancellable`: this is the main chat's turn, which cancel() can stop.
pub fn ask(question: &str, session: &str, model: Option<&str>, cancellable: bool, mut on_text: impl FnMut(&str)) -> Result<(), String> {
    let Some((port, token)) = gateway() else {
        return claude_p(question).map(|a| on_text(&a));
    };
    // The gateway takes ~50s to boot after login. Wait for it *before* sending: once a prompt has been sent we
    // never resend it, because a dropped connection doesn't mean the turn didn't run (and the agent can act on
    // the PC, so a double run could do things twice).
    if !gateway_up(port) && !(0..30).any(|_| { std::thread::sleep(Duration::from_secs(3)); gateway_up(port) }) {
        return Err("OpenClaw isn't running yet. It starts automatically at login; give it a minute and ask again.".into());
    }
    let body = serde_json::json!({
        "model": AGENT_MODEL, "stream": true, "user": session,
        "messages": [{ "role": "user", "content": question }],
    })
    .to_string();
    let mut s = TcpStream::connect_timeout(&addr(port), Duration::from_secs(3)).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(TIMEOUT)).map_err(|e| e.to_string())?;
    let model_hdr = model.map(|m| format!("x-openclaw-model: {m}\r\n")).unwrap_or_default();
    // HTTP/1.0 so Node answers without chunked encoding: the body is just SSE lines until the socket closes.
    write!(
        s,
        "POST /v1/chat/completions HTTP/1.0\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\n{model_hdr}\
         Content-Type: application/json\r\nAccept: text/event-stream\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .map_err(|e| e.to_string())?;
    if cancellable {
        CANCELLED.store(false, std::sync::atomic::Ordering::Release);
        *MAIN.lock().unwrap() = s.try_clone().ok();
    }
    // Watchdog: closes the socket at MAX_TURN so the read always ends and the "thinking" state always clears.
    let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
    let timed_out = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Ok(w) = s.try_clone() {
        let t = timed_out.clone();
        std::thread::spawn(move || {
            if stop_rx.recv_timeout(MAX_TURN) == Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                t.store(true, std::sync::atomic::Ordering::Release);
                let _ = w.shutdown(std::net::Shutdown::Both);
            }
        });
    }
    let r = parse_sse(BufReader::new(s), &mut on_text);
    let _ = stop_tx.send(());
    let r = if timed_out.load(std::sync::atomic::Ordering::Acquire) { Err("the agent took too long; stopped waiting (it may still be working)".into()) } else { r };
    if cancellable {
        MAIN.lock().unwrap().take();
        if CANCELLED.swap(false, std::sync::atomic::Ordering::AcqRel) { return Err("stopped".into()) }
    }
    r
}

/// Reads an HTTP/1.0 response carrying an OpenAI-style SSE stream, feeding text deltas to `on_text`.
fn parse_sse(r: impl BufRead, on_text: &mut impl FnMut(&str)) -> Result<(), String> {
    let mut lines = r.lines();
    let status = lines.next().ok_or("gateway closed the connection")?.map_err(|e| e.to_string())?;
    let ok = status.split(' ').nth(1) == Some("200");
    let mut got_text = false;
    let mut rest = String::new(); // error bodies
    for line in lines {
        let line = line.map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock || e.kind() == std::io::ErrorKind::TimedOut {
                "timed out waiting for the agent (it may still be working)".to_string()
            } else {
                e.to_string()
            }
        })?;
        let Some(data) = line.strip_prefix("data: ") else {
            rest += &line;
            continue;
        };
        if data == "[DONE]" {
            break;
        }
        let v: serde_json::Value = serde_json::from_str(data).map_err(|e| format!("bad stream data: {e}"))?;
        if let Some(err) = v.get("error") {
            return Err(err["message"].as_str().unwrap_or("agent error").to_string());
        }
        if let Some(t) = v["choices"][0]["delta"]["content"].as_str().filter(|t| !t.is_empty()) {
            got_text = true;
            on_text(t);
        }
    }
    match (ok, got_text) {
        (true, true) => Ok(()),
        (true, false) => Err("the agent finished without replying".into()),
        (false, _) => Err(format!("{status}\n{}", rest.trim())),
    }
}

/// No OpenClaw: answer with Claude Code directly (no streaming, no computer control).
fn claude_p(question: &str) -> Result<String, String> {
    let mut child = Command::new("claude")
        .arg("-p")
        .current_dir(home())
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("couldn't start Claude Code: {e}"))?;
    child.stdin.take().unwrap().write_all(question.as_bytes()).map_err(|e| e.to_string())?;
    let o = child.wait_with_output().map_err(|e| e.to_string())?;
    let out = String::from_utf8_lossy(&o.stdout).trim().to_string();
    if o.status.success() && !out.is_empty() { Ok(out) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) }
}

#[cfg(test)]
mod tests {
    use super::parse_sse;

    fn run(resp: &str) -> (Result<(), String>, String) {
        let mut got = String::new();
        let r = parse_sse(resp.as_bytes(), &mut |t: &str| got.push_str(t));
        (r, got)
    }

    #[test]
    fn streams_text_and_stops_at_done() {
        let (r, got) = run(
            "HTTP/1.0 200 OK\r\nContent-Type: text/event-stream\r\n\r\n\
             data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\"Hi \\\"you\\\"\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{\"content\":\" \u{1f980}\"}}]}\n\n\
             data: [DONE]\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"ignored\"}}]}\n",
        );
        assert_eq!(r, Ok(()));
        assert_eq!(got, "Hi \"you\" \u{1f980}");
    }

    #[test]
    fn reports_errors() {
        assert!(run("HTTP/1.0 401 Unauthorized\r\n\r\n{\"error\":{\"message\":\"nope\"}}").0.unwrap_err().contains("401"));
        let (r, _) = run("HTTP/1.0 200 OK\r\n\r\ndata: {\"error\":{\"message\":\"model overloaded\"}}\n");
        assert_eq!(r, Err("model overloaded".into()));
        assert!(run("HTTP/1.0 200 OK\r\n\r\ndata: [DONE]\n").0.is_err()); // empty reply is an error, not silence
        assert!(run("").0.is_err());
    }
}
