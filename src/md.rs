//! Just enough Markdown -> RTF for Claude's answers, shown in a RichEdit control.
//! Handles headings, bold/italic, inline + fenced code, bullets, numbered lists, quotes, rules, links and tables.

/// (text, accent, muted, code) colours as RGB.
pub type Palette = [(u8, u8, u8); 4];

pub fn to_rtf(md: &str, p: Palette) -> String {
    let mut o = String::from("{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Segoe UI Variable Text;}{\\f1 Cascadia Mono;}}{\\colortbl;");
    for (r, g, b) in p {
        o += &format!("\\red{r}\\green{g}\\blue{b};");
    }
    o += "}\n";
    let (mut in_code, mut table) = (false, Vec::new());
    for line in md.lines() {
        let t = line.trim_start();
        let depth = (line.len() - t.len()) as i32 / 2;
        if !in_code && t.starts_with('|') {
            // Buffer the whole table so columns can be padded to a common width.
            table.push(if t.chars().all(|c| "|-: ".contains(c)) {
                Vec::new() // separator row
            } else {
                t.trim_end().trim_matches('|').split('|').map(|c| c.trim().to_string()).collect()
            });
            continue;
        }
        flush_table(&mut o, &mut table);
        if t.starts_with("```") {
            in_code = !in_code;
            continue;
        }
        if in_code {
            o += "\\pard\\plain\\li280\\f1\\fs19\\cf4 ";
            o += &esc(line);
        } else if t.is_empty() {
            continue; // paragraph spacing comes from \sa, not blank lines
        } else if let Some((level, rest)) = heading(t) {
            o += &format!("\\pard\\plain\\sb160\\sa80\\b\\f0\\fs{}\\cf1 ", [34, 28, 24, 22, 21, 21][level - 1]);
            o += &inline(rest);
        } else if let Some(rest) = t.strip_prefix("- ").or(t.strip_prefix("* ")).or(t.strip_prefix("+ ")) {
            let li = 300 + depth * 300;
            o += &format!("\\pard\\plain\\li{li}\\fi-220\\tx{li}\\sa50\\f0\\fs21\\cf1 \\cf2\\u8226?\\cf1\\tab ");
            o += &inline(rest);
        } else if let Some((num, rest)) = numbered(t) {
            let li = 360 + depth * 300;
            o += &format!("\\pard\\plain\\li{li}\\fi-320\\tx{li}\\sa50\\f0\\fs21\\cf1 {num}.\\tab ");
            o += &inline(rest);
        } else if let Some(rest) = t.strip_prefix('>') {
            o += "\\pard\\plain\\li280\\sa80\\i\\f0\\fs21\\cf3 ";
            o += &inline(rest.trim_start());
        } else if t.len() >= 3 && ["-", "*", "_"].iter().any(|c| t.chars().all(|x| x.to_string() == *c)) {
            o += "\\pard\\plain\\sa80\\f0\\fs21\\cf3 ";
            o += &"\\u9472?".repeat(36);
        } else {
            o += "\\pard\\plain\\sa100\\f0\\fs21\\cf1 ";
            o += &inline(t);
        }
        o += "\\par\n";
    }
    flush_table(&mut o, &mut table);
    o += "}";
    o
}

/// Real RTF table (RichEdit wraps cells): first row is the header, columns sized by content.
/// Empty rows are markdown's |---| separators and are dropped.
fn flush_table(o: &mut String, rows: &mut Vec<Vec<String>>) {
    rows.retain(|r| !r.is_empty());
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let col = |c: usize| rows.iter().filter_map(move |r| r.get(c));
    // Size by content, but never narrower than the longest word (+2 for bold/padding), so words don't split.
    let want: Vec<usize> = (0..cols)
        .map(|c| {
            let word = col(c).flat_map(|s| s.split_whitespace()).map(|w| w.chars().count() + 2).max().unwrap_or(0);
            col(c).map(|s| s.chars().count()).max().unwrap_or(0).clamp(6, 40).max(word)
        })
        .collect();
    let total: usize = want.iter().sum();
    for (i, row) in rows.iter().enumerate() {
        *o += "\\trowd\\trgaph90";
        let mut sum = 0;
        for w in &want {
            sum += w;
            *o += if i == 0 { "\\clbrdrb\\brdrs\\brdrw15\\brdrcf3" } else { "" };
            *o += &format!("\\cellx{}", sum * TABLE_TWIPS / total); // cumulative, so the last edge is exact
        }
        for c in 0..cols {
            *o += if i == 0 { "\\pard\\intbl\\plain\\sa60\\b\\f0\\fs19\\cf2 " } else { "\\pard\\intbl\\plain\\sa60\\f0\\fs19\\cf1 " };
            *o += &inline(row.get(c).map_or("", String::as_str));
            *o += "\\cell";
        }
        *o += "\\row\n";
    }
    if !rows.is_empty() {
        *o += "\\pard\\plain\\fs10\\par\n"; // breathing room after the table
    }
    rows.clear();
}

/// Usable width of the answer popup's text area in twips (FLY_W 340 - 34 padding = 306px; 1px = 15 twips; minus RichEdit's inset).
const TABLE_TWIPS: usize = 4400;

fn heading(t: &str) -> Option<(usize, &str)> {
    let n = t.chars().take_while(|&c| c == '#').count();
    ((1..=6).contains(&n) && t[n..].starts_with(' ')).then(|| (n, t[n + 1..].trim()))
}

fn numbered(t: &str) -> Option<(&str, &str)> {
    let n = t.chars().take_while(char::is_ascii_digit).count();
    (n > 0 && n < 4).then(|| ())?;
    t[n..].strip_prefix(". ").or(t[n..].strip_prefix(") ")).map(|rest| (&t[..n], rest))
}

/// Inline spans: **bold**, *italic*, `code`, [text](url).
fn inline(s: &str) -> String {
    let mut o = String::new();
    let (mut bold, mut ital) = (false, false);
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        if let Some(r) = rest.strip_prefix("**").or(rest.strip_prefix("__")) {
            bold = !bold;
            o += if bold { "\\b " } else { "\\b0 " };
            rest = r;
        } else if c == '`' {
            match rest[1..].find('`') {
                Some(end) => {
                    o += "{\\f1\\fs19\\cf4 ";
                    o += &esc(&rest[1..1 + end]);
                    o += "}";
                    rest = &rest[end + 2..];
                }
                None => {
                    o += "`";
                    rest = &rest[1..];
                }
            }
        } else if c == '*' && !rest[1..].starts_with(' ') || c == '*' && ital {
            ital = !ital;
            o += if ital { "\\i " } else { "\\i0 " };
            rest = &rest[1..];
        } else if let Some((text, after)) = link(rest) {
            o += "{\\ul\\cf2 ";
            o += &esc(text);
            o += "}";
            rest = after;
        } else {
            o += &esc(&rest[..c.len_utf8()]);
            rest = &rest[c.len_utf8()..];
        }
    }
    o
}

fn link(s: &str) -> Option<(&str, &str)> {
    let close = s.strip_prefix('[')?.find("](")? + 1;
    let end = s[close..].find(')')? + close;
    Some((&s[1..close], &s[end + 1..]))
}

/// RTF-escape: braces/backslashes, and everything non-ASCII as \uN? (UTF-16, signed).
fn esc(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '\\' | '{' | '}' => {
                o.push('\\');
                o.push(c);
            }
            '\t' => o += "\\tab ",
            c if c.is_ascii_control() => {} // a NUL would end the string RichEdit reads; others are noise
            c if c.is_ascii() => o.push(c),
            c => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    o += &format!("\\u{}?", *u as i16);
                }
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    const P: Palette = [(0, 0, 0); 4];

    #[test]
    fn inline_spans() {
        assert_eq!(inline("a **b** c"), "a \\b b\\b0  c");
        assert_eq!(inline("*it* x"), "\\i it\\i0  x");
        assert_eq!(inline("use `x{y}` now"), "use {\\f1\\fs19\\cf4 x\\{y\\}} now");
        assert_eq!(inline("see [docs](http://a.b) ok"), "see {\\ul\\cf2 docs} ok");
        assert_eq!(inline("2 * 3 and `unclosed"), "2 * 3 and `unclosed");
    }

    #[test]
    fn escapes_unicode_and_braces() {
        assert_eq!(esc("{\\}"), "\\{\\\\\\}");
        assert_eq!(esc("\u{e9}"), "\\u233?");
        assert_eq!(esc("a\0b\x07c\td"), "abc\\tab d");
        assert_eq!(esc("\u{1F980}"), "\\u-10178?\\u-8832?"); // surrogate pair
    }

    #[test]
    fn blocks() {
        let r = to_rtf("# Title\n\nHello\n- one\n2. two\n```\nfn {}\n```\n| a | **bb** |\n|---|---|\n| ccc | d |\n---", P);
        assert!(r.contains("\\b\\f0\\fs34\\cf1 Title\\par"));
        assert!(r.contains("\\u8226?\\cf1\\tab one\\par"));
        assert!(r.contains(" 2.\\tab two\\par"));
        assert!(r.contains("\\f1\\fs19\\cf4 fn \\{\\}\\par"));
        assert!(r.contains("\\fs19\\cf2 a\\cell") && r.contains("\\b bb\\b0 \\cell") && r.contains("ccc\\cell"));
        assert_eq!(r.matches("\\row").count(), 2); // separator dropped
        assert!(r.contains("\\cellx4400") && !r.contains('|'));
        assert!(r.contains("\\u9472?"));
        assert!(r.starts_with("{\\rtf1") && r.ends_with('}'));
        assert!(r.is_ascii());
    }
}
