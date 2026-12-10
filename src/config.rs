// ------------------------- CONFIG -------------------------
// Tiny JSON file next to the program: output folder and Spotify keys.

use std::fs;
use std::path::{Path, PathBuf};

use crate::paths::{app_dir, home_dir};

pub const CONFIG_NAME: &str = "ytdlp_tool.json";

pub fn config_path() -> PathBuf {
    app_dir().join(CONFIG_NAME)
}

pub fn json_get_string(text: &str, key: &str) -> Option<String> {
    let k = format!("\"{key}\"");
    let p = text.find(&k)? + k.len();
    let rest = text[p..].trim_start().strip_prefix(':')?.trim_start();
    let mut it = rest.strip_prefix('"')?.chars();
    let mut out = String::new();
    while let Some(c) = it.next() {
        match c {
            '"' => return Some(out),
            '\\' => match it.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                'u' => {
                    let h: String = it.by_ref().take(4).collect();
                    if let Some(ch) = u32::from_str_radix(&h, 16).ok().and_then(char::from_u32) {
                        out.push(ch);
                    }
                }
                o => out.push(o),
            },
            o => out.push(o),
        }
    }
    None
}

fn json_escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o
}

const CFG_KEYS: [&str; 3] = ["out_dir", "spotify_id", "spotify_secret"];

pub fn cfg_get(key: &str) -> Option<String> {
    let t = fs::read_to_string(config_path()).ok()?;
    json_get_string(&t, key).filter(|s| !s.is_empty())
}

/// Updates one value while keeping all other config keys.
pub fn cfg_set(key: &str, val: &str) {
    let mut pairs = Vec::new();
    for k in CFG_KEYS {
        let cur = if k == key { Some(val.to_string()) } else { cfg_get(k) };
        if let Some(c) = cur {
            pairs.push(format!("  \"{}\": \"{}\"", k, json_escape(&c)));
        }
    }
    let _ = fs::write(config_path(), format!("{{\n{}\n}}", pairs.join(",\n")));
}

pub fn load_out_dir() -> Option<String> {
    cfg_get("out_dir")
}

pub fn save_out_dir(dir: &str) {
    cfg_set("out_dir", dir);
}

/// Last used folder (from config), otherwise "Downloads".
pub fn default_dir() -> String {
    if let Some(d) = load_out_dir() {
        if Path::new(&d).is_dir() {
            return d;
        }
    }
    if let Some(h) = home_dir() {
        let d = Path::new(&h).join("Downloads");
        if d.is_dir() {
            return d.to_string_lossy().into_owned();
        }
    }
    app_dir().to_string_lossy().into_owned()
}
