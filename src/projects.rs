//! Project commands from the chat ("I wanna start a project working on X", "open the X project"). Projects live in
//! Crab Studio (a Claude Code workspace with tabs); this module parses the commands and reads Studio's list.

use std::path::Path;

#[derive(Debug, PartialEq)]
pub enum Cmd { Start(String), Open(String), Leave, List }

pub fn slug(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { '-' }).collect();
    s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-")
}

/// Crab Studio's project names (studio\projects.json), most recently used first.
pub fn list(studio_dir: &Path) -> Vec<String> {
    let Ok(bytes) = std::fs::read(studio_dir.join("projects.json")) else { return Vec::new() };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) else { return Vec::new() };
    let mut ps: Vec<(f64, String)> = v["projects"].as_array().into_iter().flatten()
        .filter_map(|p| Some((p["used"].as_f64().unwrap_or(0.0), p["name"].as_str()?.to_string())))
        .collect();
    ps.sort_by(|a, b| b.0.total_cmp(&a.0));
    ps.into_iter().map(|(_, n)| n).collect()
}

/// The saved name best matching what was said ("the crab one" finds "Crab taskbar").
pub fn find(names: &[String], said: &str) -> Option<String> {
    let s = slug(said);
    if s.is_empty() { return None }
    names.iter().find(|n| slug(n) == s)
        .or_else(|| names.iter().find(|n| slug(n).contains(&s) || s.contains(&slug(n))))
        .or_else(|| names.iter().find(|n| s.split('-').any(|w| w.len() > 2 && slug(n).split('-').any(|nw| nw == w))))
        .cloned()
}

/// Recognises project commands in a typed or spoken message. Anything else goes to Claude as usual.
pub fn parse(q: &str) -> Option<Cmd> {
    let s: String = q.to_lowercase().chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '\'' { c } else { ' ' }).collect();
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut s = s.as_str();
    for p in ["hey claude ", "hi claude ", "ok claude ", "claude ", "please ", "can you ", "could you "] {
        s = s.strip_prefix(p).unwrap_or(s);
    }
    let s = s.strip_suffix(" please").unwrap_or(s);
    if matches!(s, "back to main chat" | "back to the main chat" | "go back to main chat" | "main chat" | "close project"
        | "close the project" | "leave project" | "leave the project" | "exit project" | "exit the project") {
        return Some(Cmd::Leave);
    }
    if matches!(s, "list projects" | "list my projects" | "show projects" | "show my projects" | "what projects do i have"
        | "what are my projects" | "my projects" | "projects") {
        return Some(Cmd::List);
    }
    let words: Vec<&str> = s.split(' ').collect();
    let at = words.iter().position(|w| *w == "project")?;
    let before = &words[..at];
    // The command has to lead the sentence ("how do I make a rust project" is a question, not a command).
    const FILLER: [&str; 10] = ["i", "want", "to", "wanna", "let's", "lets", "i'd", "like", "we", "gonna"];
    let k = before.iter().take_while(|w| FILLER.contains(w)).count();
    let verb = *before.get(k)?;
    let starting = ["start", "create", "new", "begin", "make"].contains(&verb);
    if !starting && !["open", "switch", "resume", "continue", "load", "go", "back"].contains(&verb) { return None }
    const GLUE: [&str; 9] = ["to", "the", "my", "a", "an", "new", "back", "that", "this"];
    // "start a project [working on|on|for|about|called|named] X" / "open project X" / "open the X project"
    let mut after = &words[at + 1..];
    for lead in [&["working", "on"][..], &["to", "work", "on"], &["called"], &["named"], &["on"], &["for"], &["about"], &["to"]] {
        if after.starts_with(lead) { after = &after[lead.len()..]; break }
    }
    let middle: Vec<&str> = before[k + 1..].iter().filter(|w| !GLUE.contains(w)).copied().collect();
    let name = match (after.is_empty(), middle.is_empty()) {
        (false, true) => after.join(" "),
        (true, false) => middle.join(" "),
        _ => return None,
    };
    if name.is_empty() { return None }
    Some(if starting { Cmd::Start(name) } else { Cmd::Open(name) })
}

/// "crab taskbar" -> "Crab taskbar" for display.
pub fn title(name: &str) -> String {
    let mut c = name.trim().chars();
    c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_spoken_commands() {
        assert_eq!(parse("Hey Claude, I wanna start a project working on the garage shelves."), Some(Cmd::Start("the garage shelves".into())));
        assert_eq!(parse("start a new project called Crab Voice"), Some(Cmd::Start("crab voice".into())));
        assert_eq!(parse("Open the crab voice project"), Some(Cmd::Open("crab voice".into())));
        assert_eq!(parse("switch to project garage"), Some(Cmd::Open("garage".into())));
        assert_eq!(parse("Back to main chat."), Some(Cmd::Leave));
        assert_eq!(parse("what projects do i have?"), Some(Cmd::List));
        assert_eq!(parse("how do I structure a rust project"), None);
        assert_eq!(parse("open project"), None);
        assert_eq!(parse("how do I make a rust project"), None);
        assert_eq!(parse("go back to the garage project"), Some(Cmd::Open("garage".into())));
    }

    #[test]
    fn finds_by_loose_name() {
        let names = vec!["Crab voice".to_string(), "Garage shelves".to_string()];
        assert_eq!(find(&names, "crab voice"), Some("Crab voice".into()));
        assert_eq!(find(&names, "the garage one"), Some("Garage shelves".into()));
        assert_eq!(find(&names, "telescope"), None);
    }

    #[test]
    fn lists_studio_projects_newest_first() {
        let dir = std::env::temp_dir().join(format!("crab-proj-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("projects.json"), r#"{"projects":[{"name":"Old","used":1},{"name":"New","used":5}]}"#).unwrap();
        assert_eq!(list(&dir), ["New", "Old"]);
        let _ = std::fs::remove_dir_all(dir);
    }
}
