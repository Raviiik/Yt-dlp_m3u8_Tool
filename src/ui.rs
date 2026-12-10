// ------------------------- COLORS / UI -------------------------
// ANSI colors, input, menus, screen clearing, value formatting.

use std::io::{self, Write};

use crate::banner::{Rgb, STOPS};
use crate::platform;
use crate::util::flush;

pub const RESET: &str = "\x1b[0m";
pub const LIGHT: Rgb = STOPS[0];
pub const ACCENT: Rgb = STOPS[1];
pub const DIM: Rgb = (180, 128, 132); // descriptions and hints: muted but colored
pub const RED: Rgb = (255, 170, 90); // errors (orange so it does not blend with the accent)
pub const YELLOW: Rgb = (240, 215, 120);

pub fn paint(c: Rgb, text: &str) -> String {
    format!("\x1b[38;2;{};{};{}m{}{}", c.0, c.1, c.2, text, RESET)
}

pub fn paintb(c: Rgb, text: &str) -> String {
    format!("\x1b[1m\x1b[38;2;{};{};{}m{}{}", c.0, c.1, c.2, text, RESET)
}

pub fn hr() {
    let (cols, _) = platform::term_size();
    let n = cols.saturating_sub(4).min(60);
    println!("{}", paint(DIM, &format!("  {}", "─".repeat(n))));
}

pub fn human_size(mut n: f64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    for (k, u) in units.iter().enumerate() {
        if n < 1024.0 || k == units.len() - 1 {
            return if k == 0 { format!("{:.0} {}", n, u) } else { format!("{:.1} {}", n, u) };
        }
        n /= 1024.0;
    }
    String::new()
}

pub fn fmt_time(sec: f64) -> String {
    let sec = if sec.is_finite() && sec > 0.0 { sec as i64 } else { 0 };
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn read_line() -> String {
    let mut s = String::new();
    match io::stdin().read_line(&mut s) {
        Ok(0) | Err(_) => {
            println!("\x1b[?25h");
            flush();
            std::process::exit(0);
        }
        _ => {}
    }
    s.trim_end_matches(['\r', '\n']).to_string()
}

pub fn prompt(text: &str, do_flush: bool) -> String {
    if do_flush {
        platform::flush_input();
    }
    print!("  {} {}", paintb(ACCENT, "›"), text);
    flush();
    read_line()
}

/// items: (name, description). Returns the index or None (back).
pub fn menu(title: &str, items: &[(String, String)], back: bool) -> Option<usize> {
    println!();
    println!("{}", paintb(LIGHT, &format!("  {title}")));
    for (i, (name, desc)) in items.iter().enumerate() {
        println!(
            "  {} {:<34}{}",
            paintb(ACCENT, &format!("[{}]", i + 1)),
            name,
            paint(DIM, desc)
        );
    }
    if back {
        println!("  {}", paint(DIM, "[0] ← back"));
    }
    loop {
        let raw = prompt("Choice: ", true);
        let raw = raw.trim();
        if back && raw == "0" {
            return None;
        }
        if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(n) = raw.parse::<usize>() {
                if n >= 1 && n <= items.len() {
                    return Some(n - 1);
                }
            }
        }
        println!("{}", paint(RED, "  [x] Enter a number from the list"));
    }
}

pub fn clear_screen() {
    print!("\x1b[2J\x1b[3J\x1b[H");
    let _ = io::stdout().flush();
}
