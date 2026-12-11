//! Who's working on what. Job 0 is the main crab: one quick conversation that's always free to talk.
//! Hard tasks become background agents (the mini crabs), each in its own OpenClaw session, so they run in
//! parallel without blocking the chat. Their results are passed back to the main conversation.

use std::sync::Mutex;

pub struct Job {
    pub id: u64,
    pub question: String,
    pub answer: String,
    pub running: bool,
    pub unread: bool, // finished, and the user hasn't looked yet: the crab bounces
}

static JOBS: Mutex<Vec<Job>> = Mutex::new(Vec::new());
static NEXT_ID: Mutex<u64> = Mutex::new(1);
static HISTORY: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new()); // recent main exchanges, for agent context
static RESULTS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new()); // agent results not yet told to the main crab
static EARLIER: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new()); // the previous thread, kept as background

/// Runs `f` on job `id` (0 = main, created on first use). None if that agent job is gone.
pub fn with<R>(id: u64, f: impl FnOnce(&mut Job) -> R) -> Option<R> {
    let mut jobs = JOBS.lock().unwrap();
    if id == 0 && !jobs.iter().any(|j| j.id == 0) {
        jobs.insert(0, Job { id: 0, question: String::new(), answer: String::new(), running: false, unread: false });
    }
    jobs.iter_mut().find(|j| j.id == id).map(f)
}

/// Background agents, oldest first: (id, running, unread).
pub fn agents() -> Vec<(u64, bool, bool)> {
    JOBS.lock().unwrap().iter().filter(|j| j.id != 0).map(|j| (j.id, j.running, j.unread)).collect()
}

pub fn new_agent(question: &str) -> u64 {
    let mut n = NEXT_ID.lock().unwrap();
    let id = *n;
    *n += 1;
    JOBS.lock().unwrap().push(Job { id, question: question.to_string(), answer: String::new(), running: true, unread: false });
    id
}

pub fn remove(id: u64) {
    if id != 0 { JOBS.lock().unwrap().retain(|j| j.id != id) }
}

/// `keep`: how many recent exchanges to hold.
pub fn remember_exchange(q: &str, a: &str, keep: usize) {
    let mut h = HISTORY.lock().unwrap();
    h.push((q.to_string(), a.to_string()));
    let extra = h.len().saturating_sub(keep);
    h.drain(..extra);
}

/// Puts `h` in as the chat (Clear passes an empty one) and returns the old one. The reply box starts empty.
pub fn swap_history(h: Vec<(String, String)>) -> Vec<(String, String)> {
    EARLIER.lock().unwrap().clear();
    with(0, |j| { j.question.clear(); j.answer.clear(); j.unread = false });
    std::mem::replace(&mut *HISTORY.lock().unwrap(), h)
}

pub fn agent_finished(q: &str, a: &str) { RESULTS.lock().unwrap().push((clip(q, 200), clip(a, 1500))) }

/// What the main crab should know before the user's next message: finished results (handed over once) and
/// what's still running. Empty when there's nothing to say.
pub fn notes_for_main() -> String {
    let results = std::mem::take(&mut *RESULTS.lock().unwrap());
    let running: Vec<String> =
        JOBS.lock().unwrap().iter().filter(|j| j.id != 0 && j.running).map(|j| clip(&j.question, 120)).collect();
    notes(&running, &results)
}

fn notes(running: &[String], results: &[(String, String)]) -> String {
    let mut s = String::new();
    for (q, a) in results {
        s += &format!("[a background agent you started finished \"{q}\". Its report (the user may have read it already): {a}]\n");
    }
    for q in running {
        s += &format!("[a background agent is still working on \"{q}\"]\n");
    }
    if !s.is_empty() { s.push('\n') }
    s
}

/// Recent main-chat exchanges, so a fresh agent session understands "that" and "it".
pub fn recap() -> String {
    let h = HISTORY.lock().unwrap();
    if h.is_empty() { return String::new() }
    let lines: Vec<String> =
        h.iter().skip(h.len().saturating_sub(3)).map(|(q, a)| format!("User: {}\nAssistant: {}", clip(q, 400), clip(a, 600))).collect();
    format!("[recent conversation, for context:\n{}]\n\n", lines.join("\n"))
}

/// Start a fresh thread: the visible chat clears and the model stops carrying old turns, but the last few
/// exchanges stay available as a hint for the first new message.
pub fn new_thread() {
    let mut h = HISTORY.lock().unwrap();
    if h.is_empty() { return }
    let mut e = EARLIER.lock().unwrap();
    *e = std::mem::take(&mut *h);
    let extra = e.len().saturating_sub(3);
    e.drain(..extra);
}

/// Sent once, with the first message of a new thread.
pub fn earlier_note() -> String {
    let e = EARLIER.lock().unwrap();
    if e.is_empty() { return String::new() }
    let lines: Vec<String> = e.iter().map(|(q, a)| format!("User: {}\nAssistant: {}", clip(q, 300), clip(a, 400))).collect();
    format!("[an earlier conversation, from a while ago. Use it only if this message clearly relates to it; otherwise ignore it:\n{}]\n\n", lines.join("\n"))
}

/// What the PC's crab is up to, for the Telegram side of the same agent (crab-status.md).
pub fn status_md(when: &str) -> String {
    let jobs = JOBS.lock().unwrap();
    let list = |running: bool| {
        let v: Vec<String> = jobs.iter().filter(|j| j.id != 0 && j.running == running).map(|j| if running {
            format!("- {}", clip(&j.question, 150))
        } else {
            format!("- {}: {}", clip(&j.question, 100), clip(&j.answer.replace('\n', " "), 400))
        }).collect();
        if v.is_empty() { "- none".to_string() } else { v.join("\n") }
    };
    format!("# Taskbar crab status ({when})\n\n## Background agents running\n{}\n\n## Finished, not yet opened on the PC\n{}\n", list(true), list(false))
}

/// The main chat as markdown, Claude Code style ("> question", then the reply), and the latest question.
pub fn transcript() -> (String, String) {
    let mut items = HISTORY.lock().unwrap().clone();
    let mut running = false;
    if let Some((q, a, true)) = with(0, |j| (j.question.clone(), j.answer.clone(), j.running)) { items.push((q, a)); running = true }
    let last = items.last().map(|(q, _)| q.clone()).unwrap_or_default();
    let mut t = format_transcript(&items);
    // Text already came in but the reply isn't done (tools running): say so.
    if running && !items.last().map(|(_, a)| crate::split_marker(a).0.trim().is_empty()).unwrap_or(true) { t += WORKING_NOTE }
    (t, last)
}

/// Appended to a reply that has streamed some text but is still running.
pub const WORKING_NOTE: &str = "\n\n*Working\u{2026}*";

fn format_transcript(items: &[(String, String)]) -> String {
    if items.is_empty() { return "*Ask anything below.*".into() }
    let parts: Vec<String> = items.iter().map(|(q, a)| {
        let a = crate::split_marker(a).0.trim();
        format!("> {}\n\n{}", q.replace('\n', " "), if a.is_empty() { "*Thinking\u{2026}*" } else { a })
    }).collect();
    parts.join("\n\n")
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n).collect::<String>() + "\u{2026}" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_mention_results_and_running_work() {
        assert_eq!(notes(&[], &[]), "");
        let n = notes(&["fix wifi".into()], &[("count files".into(), "3 files".into())]);
        assert!(n.contains("finished \"count files\"") && n.contains("3 files") && n.contains("still working on \"fix wifi\""));
    }

    #[test]
    fn transcript_reads_like_a_chat() {
        assert_eq!(format_transcript(&[]), "*Ask anything below.*");
        let t = format_transcript(&[("hi\nthere".into(), "Hello! [[escalate]]".into()), ("next".into(), "".into())]);
        assert_eq!(t, "> hi there\n\nHello!\n\n> next\n\n*Thinking\u{2026}*");
    }

    #[test]
    fn new_thread_moves_history_to_a_hint() {
        remember_exchange("old question", "old answer", 8);
        new_thread();
        assert!(transcript().0.starts_with("*Ask anything") || !transcript().0.contains("old question"));
        let n = earlier_note();
        assert!(n.contains("old question") && n.contains("only if this message clearly relates"));
    }

    #[test]
    fn clip_keeps_char_boundaries() {
        assert_eq!(clip("hello", 10), "hello");
        assert_eq!(clip("h\u{e9}llo", 2), "h\u{e9}\u{2026}");
    }

    #[test]
    fn agents_come_and_go() {
        let id = new_agent("task");
        assert!(agents().iter().any(|a| a.0 == id && a.1));
        with(id, |j| j.running = false);
        remove(id);
        assert!(!agents().iter().any(|a| a.0 == id));
        assert!(with(0, |j| j.id) == Some(0)); // main always exists
    }
}
