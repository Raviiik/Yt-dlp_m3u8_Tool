// ------------------------- LINK QUEUE -------------------------
// Entering links one by one or in bulk, the list, clipboard and .txt files.

use std::collections::HashSet;
use std::fs;

use crate::dialog::{clipboard_text, pick_txt};
use crate::platform::term_size;
use crate::spotify::url_dedupe_key;
use crate::ui::{hr, paint, paintb, prompt, ACCENT, DIM, LIGHT, RED};
use crate::util::{ceil_div, trunc, vis_len};

pub fn extract_urls(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = lower[i..].find("http") {
        let s = i + p;
        let plen = if lower[s..].starts_with("https://") {
            8
        } else if lower[s..].starts_with("http://") {
            7
        } else {
            i = s + 4;
            continue;
        };
        let body = &text[s + plen..];
        let end = body
            .char_indices()
            .find(|(_, c)| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
            .map(|(k, _)| k)
            .unwrap_or(body.len());
        if end > 0 {
            let url = &text[s..s + plen + end];
            out.push(url.trim_end_matches([',', ';']).to_string());
            i = s + plen + end;
        } else {
            i = s + plen;
        }
        if i >= text.len() {
            break;
        }
    }
    out
}

/// Links accumulate in a list. Above it a counter line is updated in place,
/// below it are input lines with ">". true - start, false - exit.
struct Collector<'a> {
    urls: &'a mut Vec<String>,
    seen: HashSet<String>,
    up: usize, // how many lines between the counter and the cursor
    dup: usize,
}

impl<'a> Collector<'a> {
    fn header(&self) -> String {
        let mut s = format!(
            "  {} {} {}",
            paint(ACCENT, "▸"),
            paint(LIGHT, "Links in list:"),
            paintb(ACCENT, &self.urls.len().to_string())
        );
        if self.dup > 0 {
            s.push_str(&paint(DIM, &format!("   (duplicates skipped: {})", self.dup)));
        }
        s
    }

    fn refresh(&mut self) {
        let (_, rows) = term_size();
        if self.up >= rows.saturating_sub(1) {
            // the counter scrolled off the screen - redraw it
            println!("{}", self.header());
            self.up = 1;
            return;
        }
        print!("\x1b[{}A\r{}\x1b[K\x1b[{}B\r", self.up, self.header(), self.up);
        crate::util::flush();
    }

    fn say(&mut self, text: &str) {
        println!("{text}");
        let (cols, _) = term_size();
        self.up += ceil_div(vis_len(text), cols).max(1);
    }

    fn add(&mut self, found: Vec<String>) {
        let empty = found.is_empty();
        for u in found {
            let key = url_dedupe_key(&u);
            if !self.seen.insert(key) {
                self.dup += 1;
                continue;
            }
            self.urls.push(u);
        }
        if empty {
            self.say(&paint(RED, "  [x] No links found (http:// or https:// required)."));
        }
        self.refresh();
    }
}

pub fn collect_links(urls: &mut Vec<String>, pending: &[String]) -> bool {
    let seen: HashSet<String> = urls.iter().map(|u| url_dedupe_key(u)).collect();
    let mut st = Collector { urls, seen, up: 1, dup: 0 };

    println!();
    hr();
    println!("{}", paint(DIM, "  Paste links one by one or in bulk · Enter — start · 0 — exit"));
    println!(
        "{}",
        paint(DIM, "  l — list · u — remove last · c — clear · v — from clipboard · t — from .txt")
    );
    println!("{}", st.header());
    if !pending.is_empty() {
        st.add(extract_urls(&pending.join(" ")));
    }

    loop {
        let raw = prompt("", false);
        let (cols, _) = term_size();
        st.up += ceil_div(4 + raw.chars().count(), cols).max(1);
        let low = raw.trim().to_lowercase();
        match low.as_str() {
            "0" | "q" | "quit" | "exit" => return false,
            "" => {
                if !st.urls.is_empty() {
                    return true;
                }
                st.say(&paint(RED, "  [x] List is empty — paste a link."));
            }
            "l" => {
                if st.urls.is_empty() {
                    st.say(&paint(DIM, "    list is empty"));
                }
                let n = st.urls.len();
                let start = n.saturating_sub(15);
                let first_num = n.saturating_sub(14).max(1);
                let shown: Vec<String> = st.urls[start..].to_vec();
                for (k, u) in shown.iter().enumerate() {
                    st.say(&paint(DIM, &format!("    {}. {}", first_num + k, trunc(u, 90))));
                }
                if n > 15 {
                    st.say(&paint(DIM, &format!("    … showing last 15 of {n}")));
                }
            }
            "c" => {
                st.urls.clear();
                st.seen.clear();
                st.dup = 0;
                st.refresh();
            }
            "u" => {
                if let Some(last) = st.urls.pop() {
                    st.seen.remove(&url_dedupe_key(&last));
                    st.refresh();
                }
            }
            "v" => {
                let t = clipboard_text();
                st.add(extract_urls(&t));
            }
            "t" => {
                if let Some(p) = pick_txt() {
                    match fs::read(&p) {
                        Ok(b) => {
                            let t = String::from_utf8_lossy(&b).into_owned();
                            st.add(extract_urls(&t));
                        }
                        Err(e) => st.say(&paint(RED, &format!("  [x] Failed to read file: {e}"))),
                    }
                }
            }
            _ => st.add(extract_urls(&raw)),
        }
    }
}
