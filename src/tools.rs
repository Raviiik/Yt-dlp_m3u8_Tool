// ------------------------- EXTERNAL TOOLS -------------------------
// Running yt-dlp/ffmpeg with captured output, encoder list, media duration.

use std::collections::HashSet;
use std::io;
use std::process::{Command, Stdio};

pub struct Captured {
    pub stdout: String,
    pub stderr: String,
}

pub fn run_capture(cmd: &[String]) -> io::Result<Captured> {
    let o = Command::new(&cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).output()?;
    Ok(Captured {
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    })
}

pub fn get_encoders(ffmpeg: &str) -> HashSet<String> {
    let out = match run_capture(&[ffmpeg.to_string(), "-hide_banner".into(), "-encoders".into()]) {
        Ok(c) => c.stdout,
        Err(_) => return HashSet::new(),
    };
    let mut set = HashSet::new();
    for line in out.lines() {
        let cs: Vec<char> = line.trim_start().chars().collect();
        if cs.len() < 8 || !matches!(cs[0], 'V' | 'A' | 'S') {
            continue;
        }
        if !cs[1..6].iter().all(|c| c.is_alphanumeric() || *c == '_' || *c == '.') {
            continue;
        }
        if !cs[6].is_whitespace() {
            continue;
        }
        let rest: String = cs[6..].iter().collect();
        if let Some(n) = rest.split_whitespace().next() {
            set.insert(n.to_string());
        }
    }
    set
}

pub fn parse_duration(err: &str) -> f64 {
    if let Some(p) = err.find("Duration:") {
        let rest = err[p + 9..].trim_start();
        let t: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == ':' || *c == '.').collect();
        let parts: Vec<&str> = t.split(':').collect();
        if parts.len() == 3 {
            if let (Ok(h), Ok(m), Ok(s)) =
                (parts[0].parse::<f64>(), parts[1].parse::<f64>(), parts[2].parse::<f64>())
            {
                return h * 3600.0 + m * 60.0 + s;
            }
        }
    }
    0.0
}

pub fn probe(ffmpeg: &str, src: &str) -> f64 {
    run_capture(&[ffmpeg.to_string(), "-hide_banner".into(), "-i".into(), src.to_string()])
        .map(|c| parse_duration(&c.stderr))
        .unwrap_or(0.0)
}
