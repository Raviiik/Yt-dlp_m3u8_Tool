// ------------------------- DESTINATION -------------------------
// Output folder and (for a single link) the file name; the last folder is remembered.

use std::fs;
use std::path::Path;

use crate::config::{default_dir, save_out_dir};
use crate::dialog::{pick_folder, pick_save};
use crate::entry::Entry;
use crate::paths::{resolve_dir, sanitize, strip_known_ext};
use crate::tools::run_capture;
use crate::ui::{paint, prompt, DIM, RED};
use crate::util::v;

/// Video title for the "Save as" suggestion. Falls back to "video".
fn fetch_title(ytdlp: &[String], url: &str) -> String {
    let mut cmd = ytdlp.to_vec();
    cmd.extend(v(&[
        "--no-playlist", "--skip-download", "--no-warnings", "-q", "--encoding", "utf-8",
        "--print", "%(title)s",
    ]));
    cmd.push(url.to_string());
    match run_capture(&cmd) {
        Ok(c) => match c.stdout.trim().lines().next() {
            Some(l) if !l.trim().is_empty() => sanitize(l),
            _ => "video".into(),
        },
        Err(_) => "video".into(),
    }
}

/// Folder -> (for a single link) file name. Both questions are always asked separately;
/// the last folder is remembered in the config next to the program.
pub fn ask_destination(ytdlp: &[String], entries: &[Entry], ext: &str) -> (String, String) {
    let single = entries.len() == 1;
    let default = default_dir();

    let mut folder: Option<String> = None;
    while folder.is_none() {
        let raw = prompt(&format!("Folder [Enter — {default}, o — browse, or a path]: "), true);
        let raw = raw.trim().to_string();
        let cand: String;
        if matches!(raw.to_lowercase().as_str(), "o") {
            match pick_folder(&default, "Save to") {
                Some(f) => cand = f,
                None => {
                    println!("{}", paint(DIM, "    selection cancelled"));
                    continue;
                }
            }
        } else {
            cand = if raw.is_empty() { default.clone() } else { resolve_dir(&raw) };
        }
        match fs::create_dir_all(&cand) {
            Ok(_) => folder = Some(cand),
            Err(e) => println!("{}", paint(RED, &format!("  [x] Cannot use folder: {e}"))),
        }
    }
    let mut folder = folder.unwrap_or_default();

    let mut name = String::new();
    if single {
        loop {
            let def_name = if entries[0].name.is_empty() { "video title".to_string() } else { entries[0].name.clone() };
            let raw_n = prompt(&format!("File name [Enter — {def_name}, o — browse]: "), true);
            let raw_n = raw_n.trim().trim_matches(|c: char| c == '"' || c == '\'').to_string();
            if matches!(raw_n.to_lowercase().as_str(), "o") {
                println!("{}", paint(DIM, "  getting title…"));
                let title = if entries[0].name.is_empty() { fetch_title(ytdlp, &entries[0].url) } else { entries[0].name.clone() };
                let p = match pick_save(&folder, ext, &title) {
                    Some(p) => p,
                    None => {
                        println!("{}", paint(DIM, "    selection cancelled"));
                        continue;
                    }
                };
                let par = Path::new(&p).parent().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
                if let Err(e) = fs::create_dir_all(&par) {
                    println!("{}", paint(RED, &format!("  [x] Cannot use folder: {e}")));
                    continue;
                }
                folder = par;
                let base = Path::new(&p)
                    .file_name()
                    .map(|x| x.to_string_lossy().into_owned())
                    .unwrap_or_default();
                name = sanitize(&strip_known_ext(&base));
            } else if !raw_n.is_empty() {
                name = sanitize(&strip_known_ext(&raw_n));
            }
            break;
        }
    }

    save_out_dir(&folder);
    (folder, name)
}
