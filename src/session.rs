// ------------------------- SESSION -------------------------
// Main loop: links -> preset -> folder -> batch download -> summary.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use crate::banner::show_header;
use crate::destination::ask_destination;
use crate::hls::SEARCH_TIMEOUT;
use crate::job::{make_jobs, Ctx, Job};
use crate::links::collect_links;
use crate::presets::{preset_ok, Kind, Preset, PRESETS};
use crate::progress::run_batch;
use crate::spotify::expand_entries;
use crate::ui::{
    clear_screen, fmt_time, hr, human_size, menu, paint, paintb, prompt, ACCENT, DIM, LIGHT, RED, YELLOW,
};
use crate::util::{lk, trunc};

fn summary(ctx: &Ctx, was_cancelled: bool, took: f64, workers: usize) {
    let jobs: Vec<Job> = ctx.jobs.iter().map(|j| lk(j).clone()).collect();
    let ok: Vec<&Job> = jobs.iter().filter(|j| j.status == "ok").collect();
    let fail: Vec<&Job> = jobs.iter().filter(|j| j.status == "fail").collect();
    let not_done = jobs.len() - ok.len() - fail.len();
    println!();
    hr();
    println!(
        "{}  in {}{}",
        paintb(ACCENT, "  Result"),
        fmt_time(took),
        paint(DIM, &format!("   (workers: {workers})"))
    );
    println!(
        "    done: {}   errors: {}{}{}",
        ok.len(),
        fail.len(),
        if not_done > 0 { format!("   not processed: {not_done}") } else { String::new() },
        if was_cancelled { "   (cancelled)" } else { "" }
    );
    if !ok.is_empty() {
        let total: u64 = ok.iter().map(|j| j.new).sum();
        println!("    total size: {}", paintb(LIGHT, &human_size(total as f64)));
        let old: u64 = ok.iter().map(|j| j.old).sum();
        if old > 0 {
            let d = (1.0 - total as f64 / old as f64) * 100.0;
            println!(
                "    {} → {}  ({}{:.0}%)",
                human_size(old as f64),
                paintb(LIGHT, &human_size(total as f64)),
                if d >= 0.0 { "−" } else { "+" },
                d.abs()
            );
        }
        for j in ok.iter().take(10) {
            println!("{}", paint(DIM, &format!("    {}", j.out)));
        }
        if ok.len() > 10 {
            println!("{}", paint(DIM, &format!("    … and {} more", ok.len() - 10)));
        }
    }
    for j in fail.iter().take(5) {
        let t = if j.title.is_empty() { &j.url } else { &j.title };
        println!("{}{}", paint(RED, "  [x] "), trunc(t, 80));
        let e = if j.err.is_empty() { "unknown error".to_string() } else { j.err.clone() };
        println!("{}", paint(YELLOW, &format!("    {}", trunc(&e, 220))));
    }
    if fail.len() > 5 {
        println!("{}", paint(DIM, &format!("    … and {} more errors", fail.len() - 5)));
    }
    if was_cancelled {
        println!("{}", paint(DIM, "    Incomplete temporary files removed."));
    }
}

fn print_choice(preset: &Preset, n: usize, dest: Option<(&str, &str)>) {
    println!(
        "  {} Strategy  {}{}",
        paint(ACCENT, "▸"),
        paint(LIGHT, preset.name),
        paint(DIM, &format!("   links: {n}"))
    );
    println!("  {} Format     {}", paint(ACCENT, "▸"), paint(LIGHT, preset.kind.fmt_name()));
    match preset.kind {
        Kind::Flac | Kind::Alac => println!(
            "{}",
            paint(DIM, "  Lossless relative to the downloaded audio (a lossy source will not improve)")
        ),
        Kind::VideoOrig => println!(
            "{}",
            paint(DIM, "  Video and audio are not re-encoded, only remuxed to MP4 (audio becomes AAC if incompatible)")
        ),
        Kind::VideoH264 => println!("{}", paint(DIM, "  Re-encode: H.264 CRF 22, AAC 192k audio")),
        Kind::AudioAsIs => println!(
            "{}",
            paint(DIM, "  The file is saved exactly as downloaded: no ffmpeg, no conversion")
        ),
        Kind::VideoAsIs => println!(
            "{}",
            paint(DIM, "  The file is saved exactly as downloaded: no ffmpeg, no remux, no conversion")
        ),
        _ => {}
    }
    if preset.kind.is_hls() {
        println!(
            "{}",
            paint(DIM, &format!("  Link — page, player or direct m3u8 · stream search up to {SEARCH_TIMEOUT}s"))
        );
    }
    if let Some((folder, name)) = dest {
        let extra = if name.is_empty() { String::new() } else { format!("  ·  {name}") };
        println!("  {} Folder      {}{}", paint(ACCENT, "▸"), paint(LIGHT, folder), paint(DIM, &extra));
    }
}

pub fn session(ytdlp: &[String], ffmpeg: &Option<String>, encoders: &HashSet<String>, preseed: Vec<String>) {
    let mut urls: Vec<String> = Vec::new();
    let mut pending = preseed;
    let mut first = true;
    loop {
        if !first {
            clear_screen();
            show_header();
        }
        first = false;
        if !collect_links(&mut urls, &pending) {
            return;
        }
        pending.clear();

        let avail: Vec<Preset> =
            PRESETS.iter().filter(|p| preset_ok(p.kind, ffmpeg, encoders)).cloned().collect();
        let items: Vec<(String, String)> =
            avail.iter().map(|p| (p.name.to_string(), p.desc.to_string())).collect();
        let preset = match menu("Strategy:", &items, true) {
            Some(i) => avail[i],
            None => continue,
        };

        clear_screen();
        show_header();
        print_choice(&preset, urls.len(), None);
        let entries = expand_entries(&urls, !preset.kind.is_hls());
        if entries.is_empty() {
            println!("{}", paint(RED, "  [x] Nothing to download."));
            let _ = prompt("Enter — back: ", true);
            continue;
        }
        let (out_dir, name) = ask_destination(ytdlp, &entries, preset.kind.ext());

        clear_screen();
        show_header();
        print_choice(&preset, entries.len(), Some((&out_dir, &name)));
        if entries.len() > 1 {
            let what = if preset.kind.is_hls() {
                "page title (or output)"
            } else if entries.iter().any(|e| !e.name.is_empty()) {
                "Artist - Title (Spotify), others — video title"
            } else {
                "video title"
            };
            println!("{}", paint(DIM, &format!("  File names: {what}")));
        }

        let workers = entries.len().min(4);
        let jobs = make_jobs(&entries, &out_dir, &name);
        println!("{}", paint(DIM, &format!("  Workers: {workers}   (Ctrl+C — cancel)")));
        println!();
        hr();
        let ctx = Arc::new(Ctx {
            preset,
            ytdlp: ytdlp.to_vec(),
            ffmpeg: ffmpeg.clone(),
            jobs,
            procs: Mutex::new(Vec::new()),
            reserved: Mutex::new(HashSet::new()),
            slots: Mutex::new(Vec::new()),
        });
        let (was_cancelled, took) = run_batch(&ctx, workers);
        summary(&ctx, was_cancelled, took, workers);

        println!();
        hr();
        let again = prompt("Enter — more links, q — exit: ", true).trim().to_lowercase();
        if matches!(again.as_str(), "q" | "quit" | "exit") {
            return;
        }
        urls.clear();
    }
}
