// YT-DLP TOOL - a port from Python to Rust. External crates: ureq (HTTP/TLS) and url - m3u8 search mode;
// rspotify - expanding Spotify links (track / album / playlist) into yt-dlp search queries.
// Version: MP3 only, two ffmpeg strategies, screen cleanup after selection.

mod banner;
mod config;
mod destination;
mod dialog;
mod download;
mod entry;
mod hls;
mod job;
mod links;
mod paths;
mod platform;
mod presets;
mod progress;
mod runner;
mod session;
mod spotify;
mod tools;
mod ui;
mod util;

use std::collections::HashSet;
use std::env;
use std::io;

use crate::banner::show_header;
use crate::paths::{app_dir, exe_name, find_tool, find_ytdlp};
use crate::platform::{enable_vt, install_ctrlc};
use crate::session::session;
use crate::tools::{get_encoders, run_capture};
use crate::ui::{hr, paint, DIM, RED, YELLOW};
use crate::util::{flush, trunc};

// ------------------------- MAIN -------------------------
fn real_main() {
    print!("\x1b]0;YT-DLP TOOL\x07");
    show_header();

    let ytdlp = match find_ytdlp() {
        Some(y) => y,
        None => {
            println!("{}", paint(RED, "  [x] yt-dlp not found."));
            println!("    Put {} into the bin folder next to the program: {}", exe_name("yt-dlp"), app_dir().join("bin").display());
            println!("    or add yt-dlp to PATH.");
            return;
        }
    };
    let mut ver_cmd = ytdlp.clone();
    ver_cmd.push("--version".into());
    match run_capture(&ver_cmd) {
        Ok(c) => {
            let ver = c.stdout.trim().lines().next().unwrap_or("").to_string();
            println!("{}", paint(DIM, &format!("  yt-dlp {}", trunc(&ver, 60))));
        }
        Err(e) => {
            println!("{}", paint(RED, &format!("  [x] Failed to start yt-dlp: {e}")));
            return;
        }
    }

    let mut ffmpeg = find_tool("ffmpeg");
    if let Some(f) = ffmpeg.clone() {
        match run_capture(&[f.clone(), "-version".into()]) {
            Ok(c) => {
                let l = c.stdout.lines().next().unwrap_or("").to_string();
                println!("{}", paint(DIM, &format!("  {}", trunc(&l, 70))));
            }
            Err(_) => ffmpeg = None,
        }
    }
    let encoders: HashSet<String> = match &ffmpeg {
        Some(f) => {
            let e = get_encoders(f);
            for (enc, what) in [("libmp3lame", "MP3"), ("flac", "FLAC"), ("alac", "ALAC"), ("libx264", "H.264")] {
                if !e.contains(enc) {
                    println!("{}", paint(YELLOW, &format!("  This ffmpeg build has no {enc} encoder — {what} is unavailable.")));
                }
            }
            e
        }
        None => {
            println!("{}", paint(YELLOW, "  ffmpeg not found — only the «as downloaded» strategies are available."));
            println!(
                "{}",
                paint(YELLOW, &format!("  Put {} into the bin folder next to the program or add it to PATH.", exe_name("ffmpeg")))
            );
            HashSet::new()
        }
    };
    hr();

    let preseed: Vec<String> = env::args().skip(1).collect();
    session(&ytdlp, &ffmpeg, &encoders, preseed);
}

fn main() {
    enable_vt();
    install_ctrlc();
    let _ = std::panic::catch_unwind(real_main);
    print!("\x1b[?25h");
    print!("\n  Press Enter to close the window...");
    flush();
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
}
