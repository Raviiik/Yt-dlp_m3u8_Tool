// ------------------------- JOBS -------------------------
// State of a single download and the context of a batch run.

use std::collections::HashSet;
use std::path::Path;
use std::process::Child;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::entry::Entry;
use crate::presets::Preset;
use crate::util::lk;

#[derive(Clone)]
pub struct Job {
    pub url: String,
    pub out_dir: String,
    pub name: String,
    pub tmp: String,
    pub title: String,
    pub file: String,
    pub stage: &'static str, // wait | connect | download | encode | done
    pub status: &'static str, // fail | ok | cancel
    pub frac: f64,
    pub pct: f64,
    pub speed: f64,
    pub eta: f64,
    pub known: bool,
    pub note: String,
    pub got: f64,
    pub t0: Instant,
    pub op: &'static str,
    pub old: u64,
    pub new: u64,
    pub out: String,
    pub err: String,
    pub tag_title: String,
    pub tag_artist: String,
    pub tag_album: String,
}

pub type JobRef = Arc<Mutex<Job>>;

pub struct Ctx {
    pub preset: Preset,
    pub ytdlp: Vec<String>,
    pub ffmpeg: Option<String>,
    pub jobs: Vec<JobRef>,
    pub procs: Mutex<Vec<Arc<Mutex<Child>>>>,
    pub reserved: Mutex<HashSet<String>>,
    pub slots: Mutex<Vec<Option<JobRef>>>, // slots[i] - the job currently handled by worker i
}

pub fn make_jobs(entries: &[Entry], out_dir: &str, name: &str) -> Vec<JobRef> {
    let pid = std::process::id();
    entries
        .iter()
        .enumerate()
        .map(|(k, e)| {
            Arc::new(Mutex::new(Job {
                url: e.url.clone(),
                out_dir: out_dir.to_string(),
                name: if entries.len() == 1 && !name.is_empty() { name.to_string() } else { e.name.clone() },
                tmp: Path::new(out_dir).join(format!(".ytdlp_tmp_{}_{}", pid, k + 1)).to_string_lossy().into_owned(),
                title: e.name.clone(),
                file: String::new(),
                stage: "wait",
                status: "fail",
                frac: 0.0,
                pct: 0.0,
                speed: 0.0,
                eta: 0.0,
                known: false,
                note: String::new(),
                got: 0.0,
                t0: Instant::now(),
                op: "encoding",
                old: 0,
                new: 0,
                out: String::new(),
                err: String::new(),
                tag_title: e.title.clone(),
                tag_artist: e.artist.clone(),
                tag_album: e.album.clone(),
            }))
        })
        .collect()
}

pub fn upd<F: FnOnce(&mut Job)>(job: &JobRef, f: F) {
    f(&mut lk(job));
}
