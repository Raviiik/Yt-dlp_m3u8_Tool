// ------------------------- PATHS AND FILES -------------------------
// Tool lookup, path normalization, name cleanup and file operations.

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::util::trunc;

pub fn app_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

pub fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

pub fn find_tool(base: &str) -> Option<String> {
    let name = exe_name(base);
    // first the bin folder next to the exe, then the exe folder, then the current one
    let mut folders = vec![app_dir().join("bin"), app_dir()];
    if let Ok(c) = env::current_dir() {
        folders.push(c.join("bin"));
        folders.push(c);
    }
    for f in folders {
        let p = f.join(&name);
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    let path = env::var_os("PATH")?;
    for d in env::split_paths(&path) {
        let p = d.join(&name);
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}

pub fn find_ytdlp() -> Option<Vec<String>> {
    find_tool("yt-dlp").map(|p| vec![p])
}

pub fn home_dir() -> Option<String> {
    let k = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var(k).ok().filter(|s| !s.is_empty())
}

pub fn expand_vars(s: &str) -> String {
    let cs: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c == '%' {
            if let Some(end) = cs[i + 1..].iter().position(|&x| x == '%') {
                let name: String = cs[i + 1..i + 1 + end].iter().collect();
                if let (false, Ok(val)) = (name.is_empty(), env::var(&name)) {
                    out.push_str(&val);
                    i += end + 2;
                    continue;
                }
            }
        } else if c == '$' && i + 1 < cs.len() {
            let (name, adv): (String, usize) = if cs[i + 1] == '{' {
                match cs[i + 2..].iter().position(|&x| x == '}') {
                    Some(e) => (cs[i + 2..i + 2 + e].iter().collect(), e + 3),
                    None => (String::new(), 0),
                }
            } else {
                let n: String = cs[i + 1..].iter().take_while(|x| x.is_alphanumeric() || **x == '_').collect();
                let l = n.chars().count();
                (n, l + 1)
            };
            if !name.is_empty() {
                if let Ok(val) = env::var(&name) {
                    out.push_str(&val);
                    i += adv;
                    continue;
                }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

pub fn clean_path(s: &str) -> String {
    let mut s = s.trim().to_string();
    if let Some(r) = s.strip_prefix("& ") {
        // PowerShell when dragging a file in
        s = r.trim().to_string();
    }
    let s = s
        .trim_matches(|c: char| {
            matches!(c, '"' | '\'' | '\u{201c}' | '\u{201d}' | '\u{2018}' | '\u{2019}')
        })
        .trim()
        .to_string();
    let mut s = expand_vars(&s);
    if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
        if let Some(h) = home_dir() {
            s = format!("{}{}", h, &s[1..]);
        }
    }
    s
}

pub fn sanitize(name: &str) -> String {
    let rep: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || (c as u32) < 0x20 {
                '_'
            } else {
                c
            }
        })
        .collect();
    trunc(rep.trim_matches(|c: char| c == ' ' || c == '.'), 180)
}

const KNOWN_EXT: [&str; 7] = [".mp4", ".mkv", ".webm", ".mov", ".avi", ".m4a", ".mp3"];

pub fn strip_known_ext(name: &str) -> String {
    if let Some(pos) = name.rfind('.') {
        if pos > 0 && !name[..pos].chars().all(|c| c == '.') {
            let ext = name[pos..].to_lowercase();
            if KNOWN_EXT.contains(&ext.as_str()) {
                return name[..pos].to_string();
            }
        }
    }
    name.to_string()
}

pub fn normpath(s: &str) -> String {
    PathBuf::from(s).components().collect::<PathBuf>().to_string_lossy().into_owned()
}

pub fn normcase(p: &Path) -> String {
    let s = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().into_owned();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

pub fn resolve_dir(raw: &str) -> String {
    let c = clean_path(raw);
    let mut p = std::path::absolute(&c).unwrap_or_else(|_| PathBuf::from(&c));
    if p.is_file() {
        // a file was dropped instead of a folder - use its parent folder
        if let Some(par) = p.parent() {
            p = par.to_path_buf();
        }
    }
    p.to_string_lossy().into_owned()
}

pub fn move_file(src: &str, dst: &str) -> io::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst)?;
    fs::remove_file(src)
}

pub fn remove_quiet(path: &str) {
    let p = Path::new(path);
    if p.is_file() {
        let _ = fs::remove_file(p);
    }
}
