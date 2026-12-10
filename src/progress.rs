// ------------------------- PROGRESS -------------------------
// Bars, per-worker lines and the main batch download loop.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::process::Child;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::banner::gradient;
use crate::download::worker;
use crate::job::{Ctx, Job, JobRef};
use crate::platform::{cancelled, term_size, BATCH, CANCEL};
use crate::ui::{fmt_time, human_size, paint, paintb, ACCENT, DIM, LIGHT, RED, RESET};
use crate::util::{lk, now_ms, trunc};

const SPIN: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏";

/// The bar fills from the left: the empty part is just spaces.
fn bar_str(pct: f64, width: usize) -> String {
    let filled = ((width as f64 * pct) as usize).min(width);
    let mut out = String::new();
    for i in 0..filled {
        let (r, g, b) = gradient(1.0 - i as f64 / width.saturating_sub(1).max(1) as f64);
        out.push_str(&format!("\x1b[38;2;{r};{g};{b}m█"));
    }
    out.push_str(RESET);
    out.push_str(&" ".repeat(width - filled));
    out
}

/// A block running back and forth: shows the process is alive while there is no real percentage.
fn indet_bar(width: usize, tick: u64) -> String {
    let seg = (width / 5).max(4);
    let span = width.saturating_sub(seg).max(1);
    let mut pos = (tick as usize) % (2 * span);
    if pos > span {
        pos = 2 * span - pos;
    }
    let mut out = " ".repeat(pos);
    for i in 0..seg {
        let (r, g, b) = gradient(1.0 - i as f64 / seg.saturating_sub(1).max(1) as f64);
        out.push_str(&format!("\x1b[38;2;{r};{g};{b}m█"));
    }
    out.push_str(RESET);
    out.push_str(&" ".repeat(width.saturating_sub(pos + seg)));
    out
}

/// A single worker line: its own bar, status, speed, ETA and title.
fn job_line(j: &Job, cols: usize, tick: u64, num: usize) -> String {
    let bar_w = (cols / 4).clamp(10, 30);
    let pref = if num > 0 { format!("{} ", paintb(ACCENT, &num.to_string())) } else { String::new() };
    let plen = if num > 0 { 2 } else { 0 };
    let mut color = LIGHT;
    let spin: Vec<char> = SPIN.chars().collect();
    let sp = spin[(tick as usize) % spin.len()];
    let stage = j.stage;

    let bar;
    let mut tail;
    if stage == "done" {
        if j.status == "ok" {
            bar = bar_str(1.0, bar_w);
            tail = " ready".to_string();
        } else if j.status == "cancel" {
            bar = " ".repeat(bar_w);
            tail = " cancelled".to_string();
        } else {
            bar = " ".repeat(bar_w);
            tail = " [x] error".to_string();
            color = RED;
        }
    } else if !j.note.is_empty() || !j.known {
        // progress is not known yet - animate instead of a frozen bar
        bar = indet_bar(bar_w, tick);
        let label = if !j.note.is_empty() {
            j.note.clone()
        } else if stage == "encode" {
            format!("{}…", j.op)
        } else if stage == "download" {
            "downloading…".to_string()
        } else {
            "connecting…".to_string()
        };
        let extra = if stage == "download" && j.got > 0.0 { format!("  {}", human_size(j.got)) } else { String::new() };
        tail = format!(" {sp} {label}{extra}  {}", fmt_time(j.t0.elapsed().as_secs_f64()));
    } else {
        bar = bar_str(j.pct, bar_w);
        let lab = if stage == "download" || j.op == "download" {
            "dl."
        } else {
            "conv."
        };
        let spd = if stage == "download" {
            if j.speed > 0.0 { format!("{}/s", human_size(j.speed)) } else { String::new() }
        } else if j.speed > 0.0 {
            format!("{:.1}x", j.speed)
        } else {
            String::new()
        };
        let eta = if j.eta > 0.0 { fmt_time(j.eta) } else { "--:--".to_string() };
        tail = format!(" {} {:5.1}%  {:>9}  ETA {:>7}", lab, j.pct * 100.0, spd, eta);
    }

    let cur = tail.chars().count();
    if cur < 40 {
        tail.push_str(&" ".repeat(40 - cur));
    }
    let mut line = format!("  {pref}{bar}{}", paint(color, &tail));
    let used = 2 + plen + bar_w + tail.chars().count() + 2;
    let title_w = cols as i64 - 1 - used as i64;
    if title_w >= 8 {
        let tw = title_w as usize;
        let t0 = if j.title.is_empty() { j.url.clone() } else { j.title.clone() };
        let t = if t0.chars().count() > tw { format!("{}…", trunc(&t0, tw - 1)) } else { t0 };
        line.push_str("  ");
        line.push_str(&paint(DIM, &t));
    }
    line
}

/// One line per worker; with several links a total line is added below (no second bar).
fn block_lines(ctx: &Ctx, started: Instant, workers: usize) -> Vec<String> {
    let (cols, _) = term_size();
    let tick = (now_ms() / 100) as u64;
    let slots = lk(&ctx.slots).clone();
    let mut lines = Vec::new();
    for i in 0..workers {
        match slots.get(i).and_then(|s| s.as_ref()) {
            Some(jr) => {
                let j = lk(jr);
                lines.push(job_line(&j, cols, tick, if workers > 1 { i + 1 } else { 0 }));
            }
            None => lines.push(String::new()),
        }
    }
    let total = ctx.jobs.len();
    if total > 1 {
        let mut done = 0;
        let mut sum = 0.0;
        for jr in &ctx.jobs {
            let j = lk(jr);
            if j.stage == "done" {
                done += 1;
            }
            sum += j.frac;
        }
        let pct = (sum / total as f64).min(1.0);
        let elapsed = started.elapsed().as_secs_f64();
        let eta = if pct > 0.02 { elapsed / pct - elapsed } else { 0.0 };
        lines.push(format!(
            "  {} {}",
            paint(DIM, "TOTAL"),
            paint(LIGHT, &format!("{done}/{total}  {:5.1}%  ETA {:>7}", pct * 100.0, fmt_time(eta)))
        ));
    }
    lines
}

fn draw_block(lines: &[String]) {
    let mut s = format!("\x1b[{}A", lines.len());
    for l in lines {
        s.push('\r');
        s.push_str(l);
        s.push_str("\x1b[K\n");
    }
    let mut o = io::stdout();
    let _ = o.write_all(s.as_bytes());
    let _ = o.flush();
}

fn wait_finished<T>(h: &thread::JoinHandle<T>, max: Duration) {
    let st = Instant::now();
    while !h.is_finished() && st.elapsed() < max {
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn run_batch(ctx: &Arc<Ctx>, workers: usize) -> (bool, f64) {
    let q: Arc<Mutex<VecDeque<JobRef>>> = Arc::new(Mutex::new(ctx.jobs.iter().cloned().collect()));
    *lk(&ctx.slots) = vec![None; workers];
    CANCEL.store(false, Ordering::SeqCst);
    BATCH.store(true, Ordering::SeqCst);

    let started = Instant::now();
    let mut was_cancelled = false;
    let h = block_lines(ctx, started, workers).len();
    print!("\x1b[?25l{}", "\n".repeat(h));
    let _ = io::stdout().flush();

    let handles: Vec<thread::JoinHandle<()>> = (0..workers)
        .map(|i| {
            let c = ctx.clone();
            let q = q.clone();
            thread::spawn(move || worker(&c, &q, i))
        })
        .collect();

    loop {
        if cancelled() {
            was_cancelled = true;
            break;
        }
        if handles.iter().all(|t| t.is_finished()) {
            break;
        }
        draw_block(&block_lines(ctx, started, workers));
        thread::sleep(Duration::from_millis(100));
    }

    if was_cancelled {
        let procs: Vec<Arc<Mutex<Child>>> = lk(&ctx.procs).clone();
        for p in procs {
            let _ = lk(&p).kill();
        }
        for t in handles {
            wait_finished(&t, Duration::from_secs(8));
            if t.is_finished() {
                let _ = t.join();
            }
        }
    } else {
        for t in handles {
            let _ = t.join();
        }
        draw_block(&block_lines(ctx, started, workers));
    }
    BATCH.store(false, Ordering::SeqCst);
    print!("\x1b[?25h");
    println!();
    (was_cancelled, started.elapsed().as_secs_f64())
}
