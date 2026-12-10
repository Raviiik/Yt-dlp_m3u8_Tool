// ------------------------- PROCESS RUNNER -------------------------
// Reading stdout/stderr line by line, tracking child processes, cancellable sleep.

use std::io::{self, BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::job::Ctx;
use crate::platform::cancelled;
use crate::util::lk;

pub fn read_lines<R: Read>(r: R, mut f: impl FnMut(&str)) {
    let mut rd = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match rd.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buf).into_owned();
                for piece in text.split(['\n', '\r']) {
                    if !piece.is_empty() {
                        f(piece);
                    }
                }
            }
        }
    }
}

/// Callback for stderr lines (must be Send - it runs on a reader thread).
pub type ErrHandler = Box<dyn Fn(&str) + Send>;

pub fn run_proc(
    ctx: &Ctx,
    cmd: &[String],
    mut on_line: impl FnMut(&str),
    on_err: Option<ErrHandler>,
) -> io::Result<(i32, Vec<String>)> {
    let mut child = Command::new(&cmd[0])
        .args(&cmd[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let child = Arc::new(Mutex::new(child));
    {
        lk(&ctx.procs).push(child.clone());
        if cancelled() {
            let _ = lk(&child).kill();
        }
    }
    let errs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let errs2 = errs.clone();
    let t = thread::spawn(move || {
        if let Some(se) = stderr {
            read_lines(se, |line| {
                let line = line.trim_end();
                lk(&errs2).push(line.to_string());
                if let Some(f) = &on_err {
                    f(line);
                }
            });
        }
    });
    if let Some(so) = stdout {
        read_lines(so, |l| on_line(l.trim()));
    }
    let status = lk(&child).wait();
    let st = Instant::now();
    while !t.is_finished() && st.elapsed() < Duration::from_secs(2) {
        thread::sleep(Duration::from_millis(20));
    }
    if t.is_finished() {
        let _ = t.join();
    }
    lk(&ctx.procs).retain(|p| !Arc::ptr_eq(p, &child));
    let code = status.ok().and_then(|s| s.code()).unwrap_or(-1);
    let e = lk(&errs).clone();
    Ok((code, e))
}

pub fn sleep_cancelable(ms: u64) {
    let st = Instant::now();
    while st.elapsed() < Duration::from_millis(ms) && !cancelled() {
        thread::sleep(Duration::from_millis(50));
    }
}
