// ------------------------- DOWNLOAD AND ENCODE -------------------------
// One yt-dlp run, then ffmpeg according to the chosen preset; m3u8 mode.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

use crate::hls::{find_stream_url, ACCEPT_LANG, UA};
use crate::job::{upd, Ctx, Job, JobRef};
use crate::paths::{move_file, normcase, remove_quiet, sanitize};
use crate::platform::cancelled;
use crate::presets::{audio_args, mp3_args, video_variants, Kind};
use crate::runner::run_proc;
use crate::tools::{parse_duration, probe, run_capture};
use crate::util::{lk, v};

fn num(x: &str) -> Option<f64> {
    x.trim().parse::<f64>().ok()
}

fn dl_handler(job: JobRef, dl_w: f64) -> impl FnMut(&str) {
    move |line: &str| {
        if let Some(t) = line.strip_prefix("TITLE|") {
            upd(&job, |j| {
                j.title = t.to_string();
                j.note = "starting download…".into();
            });
        } else if let Some(f) = line.strip_prefix("FILE|") {
            upd(&job, |j| j.file = f.to_string());
        } else if line.starts_with("PP|") {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() >= 3 && parts[1].contains("Merg") && parts[2] == "started" {
                upd(&job, |j| j.note = "merging video and audio…".into());
            }
        } else if line.starts_with("DL|") {
            let mut parts: Vec<&str> = line.split('|').skip(1).collect();
            while parts.len() < 5 {
                parts.push("NA");
            }
            let done = num(parts[0]);
            let total_b = num(parts[1]).filter(|x| *x != 0.0);
            let est = num(parts[2]);
            let total = total_b.or(est).filter(|x| *x != 0.0);
            let speed = num(parts[3]).unwrap_or(0.0);
            let eta = num(parts[4]).unwrap_or(0.0);
            upd(&job, |j| {
                j.stage = "download";
                j.note.clear();
                j.got = done.unwrap_or(0.0);
                if let (Some(t), Some(d)) = (total, done) {
                    j.known = true;
                    j.pct = (d / t).min(1.0);
                    j.frac = j.frac.max(j.pct * dl_w);
                }
                j.speed = speed;
                j.eta = eta;
            });
        }
    }
}

fn dl_err_handler(job: JobRef) -> Box<dyn Fn(&str) + Send> {
    Box::new(move |line: &str| {
        if line.contains("Retrying") || line.contains("retrying") {
            upd(&job, |j| j.note = "reconnecting…".into());
        }
    })
}

fn ff_handler(job: JobRef, duration: f64, dl_w: f64) -> impl FnMut(&str) {
    let mut cur = 0.0f64;
    move |line: &str| {
        let (k, val) = match line.split_once('=') {
            Some(x) => x,
            None => return,
        };
        if k == "out_time_us" || k == "out_time_ms" {
            if let Ok(n) = val.trim().parse::<i64>() {
                cur = (n as f64 / 1e6).max(0.0);
            }
        } else if k == "speed" {
            let s = num(val.trim().trim_end_matches('x')).unwrap_or(0.0);
            upd(&job, |j| j.speed = s);
        } else if k == "progress" && duration > 0.0 {
            let pct = (cur / duration).min(1.0);
            upd(&job, |j| {
                j.known = true;
                j.pct = pct;
                j.frac = j.frac.max(dl_w + (1.0 - dl_w) * pct);
                let sp = j.speed;
                j.eta = if sp > 0.0 { (duration - cur) / sp } else { 0.0 };
            });
        }
    }
}

fn reserve_path(ctx: &Ctx, folder: &str, name: &str, ext: &str) -> String {
    let mut res = lk(&ctx.reserved);
    let mut out = Path::new(folder).join(format!("{name}{ext}"));
    let mut n = 2;
    while out.exists() || res.contains(&normcase(&out)) {
        out = Path::new(folder).join(format!("{name} ({n}){ext}"));
        n += 1;
    }
    res.insert(normcase(&out));
    out.to_string_lossy().into_owned()
}

fn find_downloaded(job: &JobRef) -> String {
    let (f, tmp) = {
        let j = lk(job);
        (j.file.clone(), j.tmp.clone())
    };
    if !f.is_empty() && Path::new(&f).is_file() {
        return f;
    }
    let mut best = String::new();
    let mut best_size = 0u64;
    if let Ok(rd) = fs::read_dir(&tmp) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.ends_with(".part") || n.ends_with(".ytdl") || n.ends_with(".temp") {
                continue;
            }
            let p = e.path();
            if let Ok(m) = fs::metadata(&p) {
                if m.is_file() && m.len() > best_size {
                    best = p.to_string_lossy().into_owned();
                    best_size = m.len();
                }
            }
        }
    }
    best
}

fn last_joined(lines: &[String], n: usize) -> String {
    let start = lines.len().saturating_sub(n);
    lines[start..].join(" | ")
}

pub enum Ff {
    Ok,
    Fail,
    Cancel,
}

/// One ffmpeg run after the download.
#[allow(clippy::too_many_arguments)]
fn ffmpeg_run(
    ctx: &Ctx,
    job: &JobRef,
    src: &str,
    out: &str,
    args: &[String],
    duration: f64,
    dl_w: f64,
    pre: &[String],
) -> io::Result<Ff> {
    upd(job, |j| {
        j.pct = 0.0;
        j.known = false;
    });
    let mut cmd = v(&[
        ctx.ffmpeg.as_deref().unwrap_or("ffmpeg"),
        "-hide_banner", "-loglevel", "error", "-nostats", "-progress", "pipe:1", "-nostdin", "-y",
    ]);
    cmd.extend(pre.iter().cloned());
    cmd.push("-i".into());
    cmd.push(src.to_string());
    cmd.extend(args.iter().cloned());
    cmd.push(out.to_string());
    let (rc, errs) = run_proc(ctx, &cmd, ff_handler(job.clone(), duration, dl_w), None)?;
    if cancelled() {
        return Ok(Ff::Cancel);
    }
    if rc == 0 && fs::metadata(out).map(|m| m.is_file() && m.len() > 0).unwrap_or(false) {
        return Ok(Ff::Ok);
    }
    remove_quiet(out);
    let lines: Vec<String> = errs.into_iter().filter(|l| !l.trim().is_empty()).collect();
    upd(job, |j| {
        j.err = if lines.is_empty() { format!("ffmpeg: exit code {rc}") } else { last_joined(&lines, 2) };
    });
    Ok(Ff::Fail)
}

/// ffmpeg tags for audio presets.
fn tag_args(j: &Job) -> Vec<String> {
    let mut a = Vec::new();
    for (k, val) in [("title", &j.tag_title), ("artist", &j.tag_artist), ("album", &j.tag_album)] {
        if !val.is_empty() {
            a.push("-metadata".to_string());
            a.push(format!("{k}={val}"));
        }
    }
    a
}

fn process_inner(ctx: &Ctx, job: &JobRef, out: &mut String) -> Result<(), String> {
    if ctx.preset.kind.is_hls() {
        return process_hls(ctx, job, out);
    }
    let kind = ctx.preset.kind;
    let dl_w = if kind.is_as_is() {
        1.0
    } else if kind == Kind::VideoOrig {
        0.85
    } else {
        0.5
    };
    let fmt_sel = if kind.is_video_as_is() {
        "b" // a single file that already contains both video and audio
    } else if kind.is_video() {
        "bv*+ba/b"
    } else {
        "ba/b"
    };
    let (tmp, url, jname, out_dir) = {
        let j = lk(job);
        (j.tmp.clone(), j.url.clone(), j.name.clone(), j.out_dir.clone())
    };
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    upd(job, |j| {
        j.stage = "connect";
        j.note = "connecting…".into();
        j.t0 = Instant::now();
    });

    let mut cmd = ctx.ytdlp.clone();
    cmd.extend(v(&[
        "-q", "--progress", "--newline", "--no-playlist",
        "--encoding", "utf-8", "--windows-filenames", "-N", "4",
        "--retries", "10", "--fragment-retries", "10", "--extractor-retries", "5",
        "--socket-timeout", "30",
        "-f", fmt_sel,
        "--progress-template",
        "download:DL|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s",
        "--progress-template",
        "postprocess:PP|%(progress.postprocessor)s|%(progress.status)s",
        "--print", "before_dl:TITLE|%(title)s",
        "--print", "after_move:FILE|%(filepath)s",
        "--no-simulate",
    ]));
    if kind.is_video() {
        // Put this option before -o. Otherwise yt-dlp consumes
        // "--merge-output-format" as the value of -o (the output template).
        cmd.extend(v(&["--merge-output-format", "mkv"]));
    }
    cmd.push("-o".into());
    cmd.push(Path::new(&tmp).join("%(id)s.%(ext)s").to_string_lossy().into_owned());
    if let Some(f) = &ctx.ffmpeg {
        cmd.push("--ffmpeg-location".into());
        cmd.push(f.clone());
    }
    cmd.push(url);

    let (rc, errs) = run_proc(ctx, &cmd, dl_handler(job.clone(), dl_w), Some(dl_err_handler(job.clone())))
        .map_err(|e| e.to_string())?;
    if cancelled() {
        upd(job, |j| j.status = "cancel");
        return Ok(());
    }
    let src = find_downloaded(job);
    if rc != 0 || src.is_empty() {
        let lines: Vec<String> = errs.into_iter().filter(|l| !l.trim().is_empty()).collect();
        let errl: Vec<String> = lines.iter().filter(|l| l.starts_with("ERROR")).cloned().collect();
        let pick = if errl.is_empty() { lines } else { errl };
        upd(job, |j| {
            j.err = if pick.is_empty() {
                format!("yt-dlp exited with code {rc}")
            } else {
                last_joined(&pick, 2)
            };
        });
        return Ok(());
    }

    let old = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
    let title = {
        let mut j = lk(job);
        j.old = old;
        j.title.clone()
    };
    let stem = Path::new(&src).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let base = if !jname.is_empty() {
        jname
    } else if !sanitize(&title).is_empty() {
        sanitize(&title)
    } else {
        stem
    };

    // As-downloaded strategies: just move the file, no ffmpeg at all.
    if kind.is_as_is() {
        let src_ext = Path::new(&src)
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
            .unwrap_or_default();
        *out = reserve_path(ctx, &out_dir, &base, &src_ext);
        move_file(&src, out).map_err(|e| e.to_string())?;
        let new = fs::metadata(&*out).map(|m| m.len()).unwrap_or(0);
        let outc = out.clone();
        upd(job, |j| {
            j.out = outc;
            j.new = new;
            j.status = "ok";
        });
        return Ok(());
    }

    upd(job, |j| {
        j.stage = "encode";
        j.op = "encoding";
        j.note.clear();
        j.known = false;
        j.t0 = Instant::now();
        j.pct = 0.0;
        j.speed = 0.0;
        j.eta = 0.0;
        j.frac = j.frac.max(dl_w);
    });
    let ff = ctx.ffmpeg.clone().unwrap_or_else(|| "ffmpeg".into());
    let duration = probe(&ff, &src);
    *out = reserve_path(ctx, &out_dir, &base, kind.ext());
    let variants: Vec<Vec<String>> = if kind.is_video() {
        video_variants(kind)
    } else {
        let mut a = audio_args(kind);
        a.extend(tag_args(&lk(job)));
        vec![a]
    };
    let mut ok = false;
    for args in &variants {
        match ffmpeg_run(ctx, job, &src, out, args, duration, dl_w, &[]).map_err(|e| e.to_string())? {
            Ff::Cancel => {
                upd(job, |j| j.status = "cancel");
                return Ok(());
            }
            Ff::Ok => {
                ok = true;
                break;
            }
            Ff::Fail => {}
        }
    }
    if !ok {
        return Ok(());
    }
    upd(job, |j| j.err.clear());

    let new = fs::metadata(&*out).map(|m| m.len()).unwrap_or(0);
    let outc = out.clone();
    upd(job, |j| {
        j.out = outc;
        j.new = new;
        j.status = "ok";
    });
    Ok(())
}

/// "m3u8 stream" mode: find the stream on the page -> ffmpeg -> MP3.
fn process_hls(ctx: &Ctx, job: &JobRef, out: &mut String) -> Result<(), String> {
    let (start, jname, out_dir) = {
        let j = lk(job);
        (j.url.clone(), j.name.clone(), j.out_dir.clone())
    };
    let ff = ctx.ffmpeg.clone().ok_or_else(|| "ffmpeg not found".to_string())?;
    upd(job, |j| {
        j.stage = "connect";
        j.note = "searching for stream…".into();
        j.t0 = Instant::now();
    });

    let (found, title) = find_stream_url(job, &start);
    if cancelled() {
        upd(job, |j| j.status = "cancel");
        return Ok(());
    }
    let stream = match found {
        Ok(s) => s,
        Err(e) => {
            upd(job, |j| j.err = e);
            return Ok(());
        }
    };

    let dl_w = 0.1;
    upd(job, |j| {
        if !title.is_empty() {
            j.title = title.clone();
        }
        j.stage = "encode";
        j.op = "download";
        j.note.clear();
        j.known = false;
        j.t0 = Instant::now();
        j.pct = 0.0;
        j.speed = 0.0;
        j.eta = 0.0;
        j.frac = j.frac.max(dl_w);
    });

    let base = if !jname.is_empty() {
        jname
    } else if !sanitize(&title).is_empty() {
        sanitize(&title)
    } else {
        "output".to_string()
    };
    let hls_kind = ctx.preset.kind;
    *out = reserve_path(ctx, &out_dir, &base, hls_kind.ext());

    let headers = format!("User-Agent: {UA}\r\nReferer: {start}\r\nAccept-Language: {ACCEPT_LANG}\r\n");
    let pre = vec!["-headers".to_string(), headers];

    // duration (for the percentage) - ffmpeg reports it for VOD playlists
    let mut pcmd = vec![ff, "-hide_banner".to_string()];
    pcmd.extend(pre.iter().cloned());
    pcmd.push("-i".into());
    pcmd.push(stream.clone());
    let duration = run_capture(&pcmd).map(|c| parse_duration(&c.stderr)).unwrap_or(0.0);
    if cancelled() {
        upd(job, |j| j.status = "cancel");
        return Ok(());
    }

    let args = if hls_kind == Kind::HlsMp4 {
        v(&["-map", "0:v:0?", "-map", "0:a?", "-c", "copy", "-bsf:a", "aac_adtstoasc", "-movflags", "+faststart"])
    } else {
        mp3_args(Kind::Mp3Best)
    };
    let res = ffmpeg_run(ctx, job, &stream, out, &args, duration, dl_w, &pre).map_err(|e| e.to_string())?;
    match res {
        Ff::Cancel => {
            upd(job, |j| j.status = "cancel");
            return Ok(());
        }
        Ff::Fail => return Ok(()),
        Ff::Ok => {}
    }

    let new = fs::metadata(&*out).map(|m| m.len()).unwrap_or(0);
    let outc = out.clone();
    upd(job, |j| {
        j.out = outc;
        j.new = new;
        j.err.clear();
        j.status = "ok";
    });
    Ok(())
}

fn process_job(ctx: &Ctx, job: &JobRef) {
    let mut out = String::new();
    let r = process_inner(ctx, job, &mut out);
    if let Err(e) = r {
        upd(job, |j| j.err = e);
    }
    let (status, tmp) = {
        let j = lk(job);
        (j.status, j.tmp.clone())
    };
    if status != "ok" && !out.is_empty() {
        remove_quiet(&out);
    }
    let _ = fs::remove_dir_all(&tmp);
    upd(job, |j| {
        j.stage = "done";
        j.note.clear();
        j.frac = 1.0;
    });
}

pub fn worker(ctx: &Ctx, q: &Mutex<VecDeque<JobRef>>, slot: usize) {
    while !cancelled() {
        let job = match lk(q).pop_front() {
            Some(j) => j,
            None => return,
        };
        lk(&ctx.slots)[slot] = Some(job.clone());
        process_job(ctx, &job);
    }
}
