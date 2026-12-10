// ------------------------- M3U8 STREAM SEARCH -------------------------
// Crawling pages, iframe/embed/video tags and locating a direct stream link.

use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::time::{Duration, Instant};

use crate::job::{upd, JobRef};
use crate::platform::cancelled;
use crate::runner::sleep_cancelable;
use crate::util::trunc;

pub const SEARCH_TIMEOUT: u64 = 30; // how many seconds to look for a stream link
pub const REQUEST_TIMEOUT: u64 = 20; // timeout of a single HTTP request
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36";
pub const ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
pub const ACCEPT_LANG: &str = "ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7";

fn forbidden(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>')
}

/// https?://[^\s"'<>]+?\.m3u8(?:\?[^\s"'<>]*)?  - first match.
pub fn find_m3u8(text: &str) -> Option<String> {
    let mut from = 0;
    while let Some(p) = text[from..].find("http") {
        let s = from + p;
        let rest = &text[s..];
        let plen = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else {
            from = s + 4;
            continue;
        };
        let body = &text[s + plen..];
        let run_end = body.char_indices().find(|(_, c)| forbidden(*c)).map(|(i, _)| i).unwrap_or(body.len());
        let run = &body[..run_end];
        if let Some(k) = run.match_indices(".m3u8").map(|(i, _)| i).find(|&i| i >= 1) {
            let mut end = s + plen + k + 5;
            if text[end..].starts_with('?') {
                let q = &text[end + 1..];
                let qe = q.char_indices().find(|(_, c)| forbidden(*c)).map(|(i, _)| i).unwrap_or(q.len());
                end += 1 + qe;
            }
            return Some(text[s..end].to_string());
        }
        from = s + 4;
    }
    None
}

pub fn html_unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Tag attributes from position k up to '>' -> (attributes, position after '>').
fn parse_attrs(html: &str, mut k: usize) -> (Vec<(String, String)>, usize) {
    let b = html.as_bytes();
    let mut attrs = Vec::new();
    loop {
        while k < b.len() && (b[k].is_ascii_whitespace() || b[k] == b'/') {
            k += 1;
        }
        if k >= b.len() {
            return (attrs, b.len());
        }
        if b[k] == b'>' {
            return (attrs, k + 1);
        }
        let ns = k;
        while k < b.len() && !b[k].is_ascii_whitespace() && !matches!(b[k], b'=' | b'>' | b'/') {
            k += 1;
        }
        if k == ns {
            k += 1;
            continue;
        }
        let name = html[ns..k].to_ascii_lowercase();
        while k < b.len() && b[k].is_ascii_whitespace() {
            k += 1;
        }
        let mut val = String::new();
        if k < b.len() && b[k] == b'=' {
            k += 1;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && (b[k] == b'"' || b[k] == b'\'') {
                let q = b[k];
                k += 1;
                let vs = k;
                while k < b.len() && b[k] != q {
                    k += 1;
                }
                val = html[vs..k].to_string();
                if k < b.len() {
                    k += 1;
                }
            } else {
                let vs = k;
                while k < b.len() && !b[k].is_ascii_whitespace() && b[k] != b'>' {
                    k += 1;
                }
                val = html[vs..k].to_string();
            }
        }
        attrs.push((name, html_unescape(&val)));
    }
}

/// src of iframe / embed / video (scripts, styles and comments are skipped like in html.parser).
pub fn extract_embeds(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lb.len() {
        if lb[i] != b'<' {
            i += 1;
            continue;
        }
        if lower[i..].starts_with("<!--") {
            i = lower[i + 4..].find("-->").map(|k| i + 4 + k + 3).unwrap_or(lb.len());
            continue;
        }
        let mut j = i + 1;
        while j < lb.len() && lb[j].is_ascii_alphanumeric() {
            j += 1;
        }
        let name = &lower[i + 1..j];
        if name.is_empty() {
            i += 1;
            continue;
        }
        if name == "script" || name == "style" {
            let close = format!("</{name}");
            i = lower[j..].find(&close).map(|k| j + k).unwrap_or(lb.len());
            if i == j {
                i += 1;
            }
            continue;
        }
        let (attrs, end) = parse_attrs(html, j);
        if matches!(name, "iframe" | "embed" | "video") {
            if let Some((_, src)) = attrs.iter().find(|(k, _)| k == "src") {
                if !src.is_empty() {
                    out.push(src.clone());
                }
            }
        }
        i = end.max(i + 1);
    }
    out
}

pub fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let a = lower.find("<title")?;
    let gt = lower[a..].find('>')? + a + 1;
    let e = lower[gt..].find("</title")? + gt;
    let t = html_unescape(&html[gt..e]);
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

pub fn http_get(agent: &ureq::Agent, u: &str) -> Result<String, String> {
    let resp = agent
        .get(u)
        .set("User-Agent", UA)
        .set("Accept", ACCEPT)
        .set("Accept-Language", ACCEPT_LANG)
        .call()
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    resp.into_reader().take(20_000_000).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Looks for an m3u8 link for up to SEARCH_TIMEOUT seconds. Returns (link | error, page title).
pub fn find_stream_url(job: &JobRef, start: &str) -> (Result<String, String>, String) {
    // A direct m3u8 was passed - do not search
    if start.to_lowercase().contains(".m3u8") {
        return (Ok(start.to_string()), String::new());
    }
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(REQUEST_TIMEOUT)).build();
    let end = Instant::now() + Duration::from_secs(SEARCH_TIMEOUT);
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(start.to_string());
    let mut title = String::new();
    let mut last_err = String::new();

    while Instant::now() < end && !cancelled() {
        let cur = match queue.pop_front() {
            Some(c) => c,
            None => break,
        };
        if !visited.insert(cur.clone()) {
            continue;
        }
        upd(job, |j| j.note = format!("searching stream: {}", trunc(&cur, 30)));
        let text = match http_get(&agent, &cur) {
            Ok(t) => t,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        if title.is_empty() {
            if let Some(t) = extract_title(&text) {
                title = t;
            }
        }
        // 1. Direct m3u8 links in the text
        if let Some(m) = find_m3u8(&text) {
            return (Ok(m), title);
        }
        // 2. iframe/embed/video - enqueue
        if let Ok(base) = url::Url::parse(&cur) {
            for src in extract_embeds(&text) {
                if let Ok(abs) = base.join(&src) {
                    let abs = abs.to_string();
                    if !visited.contains(&abs) {
                        queue.push_back(abs);
                    }
                }
            }
        }
        sleep_cancelable(1000);
    }
    let mut msg = format!("No m3u8 link found within {SEARCH_TIMEOUT}s.");
    if !last_err.is_empty() {
        msg.push_str(&format!(" Last error: {last_err}"));
    }
    (Err(msg), title)
}
