// Small shared helpers: locks, output, strings, time.

use std::io::{self, Write};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn flush() {
    let _ = io::stdout().flush();
}

pub fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

pub fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

pub fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

/// String length ignoring ANSI escape sequences.
pub fn vis_len(s: &str) -> usize {
    let cs: Vec<char> = s.chars().collect();
    let mut n = 0;
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '\x1b' && i + 1 < cs.len() && cs[i + 1] == '[' {
            let mut j = i + 2;
            while j < cs.len() && (cs[j].is_ascii_digit() || cs[j] == ';' || cs[j] == '?') {
                j += 1;
            }
            if j < cs.len() && cs[j].is_ascii_alphabetic() {
                i = j + 1;
                continue;
            }
        }
        n += 1;
        i += 1;
    }
    n
}

pub fn ceil_div(a: usize, b: usize) -> usize {
    (a + b.max(1) - 1) / b.max(1)
}
