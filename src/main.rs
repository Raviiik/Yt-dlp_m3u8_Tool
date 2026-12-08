// YT-DLP TOOL — порт с Python на Rust. Внешние крейты: ureq (HTTP/TLS) и url — только для режима поиска m3u8.
// Версия: только MP3, две стратегии ffmpeg, очистка экрана после выбора.

use std::collections::{HashSet, VecDeque};
use std::env;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// ───────────────────────── ПЛАТФОРМА ─────────────────────────
static CANCEL: AtomicBool = AtomicBool::new(false);
static BATCH: AtomicBool = AtomicBool::new(false);
const INT_MSG: &str = "\x1b[?25h\n  Прервано.\n";

/// true — процесс нужно завершить (Ctrl+C вне загрузки).
fn on_interrupt() -> bool {
    if BATCH.load(Ordering::SeqCst) {
        CANCEL.store(true, Ordering::SeqCst);
        false
    } else {
        true
    }
}

fn cancelled() -> bool {
    CANCEL.load(Ordering::SeqCst)
}

#[cfg(windows)]
mod plat {
    use std::os::raw::c_void;

    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Coord {
        x: i16,
        y: i16,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct SmallRect {
        left: i16,
        top: i16,
        right: i16,
        bottom: i16,
    }
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Csbi {
        size: Coord,
        cursor: Coord,
        attrs: u16,
        window: SmallRect,
        max: Coord,
    }

    extern "system" {
        fn GetStdHandle(n: u32) -> Handle;
        fn GetConsoleMode(h: Handle, mode: *mut u32) -> i32;
        fn SetConsoleMode(h: Handle, mode: u32) -> i32;
        fn GetConsoleScreenBufferInfo(h: Handle, info: *mut Csbi) -> i32;
        fn FlushConsoleInputBuffer(h: Handle) -> i32;
        fn SetConsoleCtrlHandler(f: Option<unsafe extern "system" fn(u32) -> i32>, add: i32) -> i32;
    }

    const STD_INPUT: u32 = -10i32 as u32;
    const STD_OUTPUT: u32 = -11i32 as u32;

    pub fn enable_vt() {
        unsafe {
            let h = GetStdHandle(STD_OUTPUT);
            let mut mode = 0u32;
            if GetConsoleMode(h, &mut mode) != 0 {
                SetConsoleMode(h, mode | 0x0004);
            }
        }
    }

    pub fn term_size() -> Option<(usize, usize)> {
        unsafe {
            let h = GetStdHandle(STD_OUTPUT);
            let mut i = Csbi::default();
            if GetConsoleScreenBufferInfo(h, &mut i) == 0 {
                return None;
            }
            let c = (i.window.right - i.window.left + 1) as i32;
            let r = (i.window.bottom - i.window.top + 1) as i32;
            if c > 0 && r > 0 {
                Some((c as usize, r as usize))
            } else {
                None
            }
        }
    }

    pub fn flush_input() {
        unsafe {
            FlushConsoleInputBuffer(GetStdHandle(STD_INPUT));
        }
    }

    unsafe extern "system" fn handler(t: u32) -> i32 {
        if t == 0 || t == 1 {
            if super::on_interrupt() {
                use std::io::Write;
                let mut o = std::io::stdout();
                let _ = o.write_all(super::INT_MSG.as_bytes());
                let _ = o.flush();
                std::process::exit(130);
            }
            1
        } else {
            0
        }
    }

    pub fn install_ctrlc() {
        unsafe {
            SetConsoleCtrlHandler(Some(handler), 1);
        }
    }
}

#[cfg(unix)]
mod plat {
    use std::os::raw::{c_int, c_ulong, c_ushort};

    #[repr(C)]
    struct Winsize {
        row: c_ushort,
        col: c_ushort,
        x: c_ushort,
        y: c_ushort,
    }

    extern "C" {
        fn ioctl(fd: c_int, req: c_ulong, ...) -> c_int;
        fn tcflush(fd: c_int, q: c_int) -> c_int;
        fn signal(sig: c_int, h: usize) -> usize;
        fn write(fd: c_int, buf: *const u8, n: usize) -> isize;
        fn _exit(code: c_int) -> !;
    }

    #[cfg(target_os = "linux")]
    const TIOCGWINSZ: c_ulong = 0x5413;
    #[cfg(not(target_os = "linux"))]
    const TIOCGWINSZ: c_ulong = 0x4008_7468;

    #[cfg(target_os = "linux")]
    const TCIFLUSH: c_int = 0;
    #[cfg(not(target_os = "linux"))]
    const TCIFLUSH: c_int = 1;

    pub fn enable_vt() {}

    pub fn term_size() -> Option<(usize, usize)> {
        let mut ws = Winsize { row: 0, col: 0, x: 0, y: 0 };
        let r = unsafe { ioctl(1, TIOCGWINSZ, &mut ws as *mut Winsize) };
        if r == 0 && ws.col > 0 && ws.row > 0 {
            Some((ws.col as usize, ws.row as usize))
        } else {
            None
        }
    }

    pub fn flush_input() {
        unsafe {
            tcflush(0, TCIFLUSH);
        }
    }

    extern "C" fn handler(_: c_int) {
        if super::on_interrupt() {
            let m = super::INT_MSG.as_bytes();
            unsafe {
                write(1, m.as_ptr(), m.len());
                _exit(130);
            }
        }
    }

    pub fn install_ctrlc() {
        unsafe {
            signal(2, handler as usize);
        }
    }
}

fn term_size() -> (usize, usize) {
    plat::term_size().unwrap_or((80, 20))
}

// Системные диалоги (аналог tkinter): PowerShell / osascript / zenity.
#[cfg(windows)]
mod dlg {
    use std::process::Command;

    fn q(s: &str) -> String {
        format!("'{}'", s.replace('\'', "''"))
    }
    fn ps(script: String) -> Command {
        let mut c = Command::new("powershell");
        c.args(["-NoProfile", "-STA", "-Command"]).arg(script);
        c
    }
    const HEAD: &str = "Add-Type -AssemblyName System.Windows.Forms; \
        [Console]::OutputEncoding=[System.Text.Encoding]::UTF8; \
        $o=New-Object System.Windows.Forms.Form; $o.TopMost=$true; ";

    pub fn folder(initial: &str, title: &str) -> Command {
        ps(format!(
            "{HEAD}$d=New-Object System.Windows.Forms.FolderBrowserDialog; \
             $d.Description={}; $d.SelectedPath={}; \
             if($d.ShowDialog($o) -eq [System.Windows.Forms.DialogResult]::OK){{Write-Output $d.SelectedPath}}",
            q(title),
            q(initial)
        ))
    }
    pub fn open_txt() -> Command {
        ps(format!(
            "{HEAD}$d=New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Title={}; $d.Filter={}; \
             if($d.ShowDialog($o) -eq [System.Windows.Forms.DialogResult]::OK){{Write-Output $d.FileName}}",
            q("Файл со ссылками"),
            q("Текст|*.txt;*.list;*.csv|Все файлы|*.*")
        ))
    }
    pub fn save(dir: &str, ext: &str, name: &str) -> Command {
        let e = ext.trim_start_matches('.');
        ps(format!(
            "{HEAD}$d=New-Object System.Windows.Forms.SaveFileDialog; \
             $d.Title={}; $d.InitialDirectory={}; $d.FileName={}; $d.DefaultExt={}; \
             $d.Filter={}; $d.OverwritePrompt=$false; \
             if($d.ShowDialog($o) -eq [System.Windows.Forms.DialogResult]::OK){{Write-Output $d.FileName}}",
            q("Куда сохранить и под каким именем"),
            q(dir),
            q(name),
            q(e),
            q(&format!("Аудио|*{ext}|Все файлы|*.*"))
        ))
    }
    pub fn clipboards() -> Vec<Command> {
        vec![ps(
            "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; Get-Clipboard -Raw".to_string(),
        )]
    }
}

#[cfg(target_os = "macos")]
mod dlg {
    use std::process::Command;

    fn esc(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }
    fn osa(script: String) -> Command {
        let mut c = Command::new("osascript");
        c.arg("-e").arg(script);
        c
    }
    pub fn folder(initial: &str, title: &str) -> Command {
        osa(format!(
            "POSIX path of (choose folder with prompt \"{}\" default location POSIX file \"{}\")",
            esc(title),
            esc(initial)
        ))
    }
    pub fn open_txt() -> Command {
        osa("POSIX path of (choose file with prompt \"Файл со ссылками\")".to_string())
    }
    pub fn save(dir: &str, ext: &str, name: &str) -> Command {
        osa(format!(
            "POSIX path of (choose file name with prompt \"Куда сохранить и под каким именем\" \
             default name \"{}{}\" default location POSIX file \"{}\")",
            esc(name),
            esc(ext),
            esc(dir)
        ))
    }
    pub fn clipboards() -> Vec<Command> {
        vec![Command::new("pbpaste")]
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod dlg {
    use std::process::Command;

    pub fn folder(initial: &str, title: &str) -> Command {
        let mut c = Command::new("zenity");
        c.args(["--file-selection", "--directory"])
            .arg(format!("--title={title}"))
            .arg(format!("--filename={}/", initial.trim_end_matches('/')));
        c
    }
    pub fn open_txt() -> Command {
        let mut c = Command::new("zenity");
        c.args(["--file-selection", "--title=Файл со ссылками"])
            .arg("--file-filter=Текст | *.txt *.list *.csv")
            .arg("--file-filter=Все файлы | *");
        c
    }
    pub fn save(dir: &str, ext: &str, name: &str) -> Command {
        let mut c = Command::new("zenity");
        c.args(["--file-selection", "--save", "--title=Куда сохранить и под каким именем"])
            .arg(format!("--filename={}/{}{}", dir.trim_end_matches('/'), name, ext));
        c
    }
    pub fn clipboards() -> Vec<Command> {
        let mut a = Command::new("wl-paste");
        a.arg("-n");
        let mut b = Command::new("xclip");
        b.args(["-selection", "clipboard", "-o"]);
        let mut c = Command::new("xsel");
        c.arg("-ob");
        vec![a, b, c]
    }
}

// ───────────────────────── УТИЛИТЫ ─────────────────────────
fn lk<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn flush() {
    let _ = io::stdout().flush();
}

fn trunc(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

fn v(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn now_ms() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0)
}

// ───────────────────────── БАННЕР ─────────────────────────
const TEXT: &str = "YT-DLP";
const SCALE_X: usize = 2;
const SCALE_Y: usize = 1;

type Rgb = (i32, i32, i32);

// цвета сняты со скриншота-референса: красный сверху → бледно-розовый снизу
const STOPS: [Rgb; 3] = [(254, 70, 70), (230, 105, 108), (206, 140, 146)];

fn glyph(ch: char) -> [&'static str; 7] {
    match ch {
        'Y' => ["#...#", "#...#", ".#.#.", "..#..", "..#..", "..#..", "..#.."],
        'T' => ["#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."],
        '-' => [".....", ".....", ".....", ".###.", ".....", ".....", "....."],
        'D' => ["####.", "#...#", "#...#", "#...#", "#...#", "#...#", "####."],
        'L' => ["#....", "#....", "#....", "#....", "#....", "#....", "#####"],
        'P' => ["####.", "#...#", "#...#", "####.", "#....", "#....", "#...."],
        _ => [".....", ".....", ".....", ".....", ".....", ".....", "....."],
    }
}

fn gradient(t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let seg = t * (STOPS.len() - 1) as f64;
    let i = (seg as usize).min(STOPS.len() - 2);
    let f = seg - i as f64;
    let (a, b) = (STOPS[i], STOPS[i + 1]);
    let m = |x: i32, y: i32| (x as f64 + (y - x) as f64 * f) as i32;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

fn render(text: &str) -> String {
    let height = 7 * SCALE_Y;
    let mut lines = Vec::new();
    for y in 0..height {
        let row_src = y / SCALE_Y;
        let t = if height > 1 { y as f64 / (height - 1) as f64 } else { 0.0 };
        let (r, g, b) = gradient(t);
        let color = format!("\x1b[38;2;{r};{g};{b}m");
        let mut line = String::new();
        for ch in text.chars() {
            let g = glyph(ch)[row_src];
            for px in g.chars() {
                if px == '#' {
                    line.push_str(&"█".repeat(SCALE_X));
                } else {
                    line.push_str(&" ".repeat(SCALE_X));
                }
            }
            line.push_str(&" ".repeat(SCALE_X));
        }
        lines.push(format!("{color}{line}\x1b[0m"));
    }
    lines.join("\n")
}

fn clear_screen() {
    print!("\x1b[2J\x1b[3J\x1b[H");
    flush();
}

fn show_header() {
    println!();
    println!("{}", render(TEXT));
    println!("{}", paint(DIM, "   загрузчик · пресеты · очередь ссылок"));
    println!();
}

// ───────────────────────── ЦВЕТА / UI ─────────────────────────
const RESET: &str = "\x1b[0m";
const LIGHT: Rgb = STOPS[0];
const ACCENT: Rgb = STOPS[1];
const DIM: Rgb = (180, 128, 132); // описания и подсказки: приглушённый, но с цветом
const RED: Rgb = (255, 170, 90); // ошибки (оранжевый, чтобы не сливался с акцентом)
const YELLOW: Rgb = (240, 215, 120);

fn paint(c: Rgb, text: &str) -> String {
    format!("\x1b[38;2;{};{};{}m{}{}", c.0, c.1, c.2, text, RESET)
}

fn paintb(c: Rgb, text: &str) -> String {
    format!("\x1b[1m\x1b[38;2;{};{};{}m{}{}", c.0, c.1, c.2, text, RESET)
}

fn hr() {
    let (cols, _) = term_size();
    let n = cols.saturating_sub(4).min(60);
    println!("{}", paint(DIM, &format!("  {}", "─".repeat(n))));
}

fn human_size(mut n: f64) -> String {
    let units = ["Б", "КБ", "МБ", "ГБ", "ТБ"];
    for (k, u) in units.iter().enumerate() {
        if n < 1024.0 || k == units.len() - 1 {
            return if k == 0 { format!("{:.0} {}", n, u) } else { format!("{:.1} {}", n, u) };
        }
        n /= 1024.0;
    }
    String::new()
}

fn fmt_time(sec: f64) -> String {
    let sec = if sec.is_finite() && sec > 0.0 { sec as i64 } else { 0 };
    let h = sec / 3600;
    let m = (sec % 3600) / 60;
    let s = sec % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn read_line() -> String {
    let mut s = String::new();
    match io::stdin().read_line(&mut s) {
        Ok(0) | Err(_) => {
            print!("\x1b[?25h\n");
            flush();
            std::process::exit(0);
        }
        _ => {}
    }
    s.trim_end_matches(['\r', '\n']).to_string()
}

fn prompt(text: &str, do_flush: bool) -> String {
    if do_flush {
        plat::flush_input();
    }
    print!("  {} {}", paintb(ACCENT, "›"), text);
    flush();
    read_line()
}

/// items: (название, описание). Возвращает индекс или None (назад).
fn menu(title: &str, items: &[(String, String)], back: bool) -> Option<usize> {
    println!();
    println!("{}", paintb(LIGHT, &format!("  {title}")));
    for (i, (name, desc)) in items.iter().enumerate() {
        println!(
            "  {} {:<34}{}",
            paintb(ACCENT, &format!("[{}]", i + 1)),
            name,
            paint(DIM, desc)
        );
    }
    if back {
        println!("  {}", paint(DIM, "[0] ← назад"));
    }
    loop {
        let raw = prompt("Выбор: ", true);
        let raw = raw.trim();
        if back && raw == "0" {
            return None;
        }
        if !raw.is_empty() && raw.chars().all(|c| c.is_ascii_digit()) {
            if let Ok(n) = raw.parse::<usize>() {
                if n >= 1 && n <= items.len() {
                    return Some(n - 1);
                }
            }
        }
        println!("{}", paint(RED, "  ✖ Введи номер из списка"));
    }
}

// ───────────────────────── ПРЕСЕТЫ ─────────────────────────
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Mp3Best,
    Mp3Small,
    Flac,
    Alac,
    Original,
    VideoOrig,
    VideoH264,
    Hls,
    HlsMp4,
}

impl Kind {
    /// Расширение результата. Для «Оригинала» пусто: оно берётся у скачанного файла.
    fn ext(self) -> &'static str {
        match self {
            Kind::Mp3Best | Kind::Mp3Small | Kind::Hls => ".mp3",
            Kind::HlsMp4 | Kind::VideoOrig | Kind::VideoH264 => ".mp4",
            Kind::Flac => ".flac",
            Kind::Alac => ".m4a",
            Kind::Original => "",
        }
    }

    fn fmt_name(self) -> &'static str {
        match self {
            Kind::Mp3Best | Kind::Mp3Small | Kind::Hls => "MP3",
            Kind::HlsMp4 | Kind::VideoOrig | Kind::VideoH264 => "MP4",
            Kind::Flac => "FLAC",
            Kind::Alac => "ALAC (M4A)",
            Kind::Original => "как скачан",
        }
    }

    /// Кодер ffmpeg, который нужен стратегии (None — ffmpeg не нужен).
    fn encoder(self) -> Option<&'static str> {
        match self {
            Kind::Mp3Best | Kind::Mp3Small | Kind::Hls => Some("libmp3lame"),
            Kind::Flac => Some("flac"),
            Kind::Alac => Some("alac"),
            Kind::VideoH264 => Some("libx264"),
            Kind::Original | Kind::HlsMp4 | Kind::VideoOrig => None,
        }
    }

    fn is_video(self) -> bool {
        matches!(self, Kind::VideoOrig | Kind::VideoH264)
    }

    fn is_hls(self) -> bool {
        matches!(self, Kind::Hls | Kind::HlsMp4)
    }
}

fn preset_ok(k: Kind, ffmpeg: &Option<String>, enc: &HashSet<String>) -> bool {
    if matches!(k, Kind::HlsMp4 | Kind::VideoOrig) {
        return ffmpeg.is_some(); // -c copy, кодер не нужен
    }
    match k.encoder() {
        None => true,
        Some(e) => ffmpeg.is_some() && enc.contains(e),
    }
}

#[derive(Clone, Copy)]
struct Preset {
    name: &'static str,
    desc: &'static str,
    kind: Kind,
}

const PRESETS: [Preset; 9] = [
    Preset {
        name: "Оригинал → MP4 (без перекодирования)",
        desc: "лучшее видео + звук как есть, ffmpeg только пересобирает в MP4",
        kind: Kind::VideoOrig,
    },
    Preset {
        name: "MP4 — H.264 (перекодирование)",
        desc: "лучшее видео → ffmpeg libx264 CRF 22 + AAC 192k, играет везде",
        kind: Kind::VideoH264,
    },
    Preset {
        name: "MP3 — максимальное качество",
        desc: "лучший звук → ffmpeg libmp3lame VBR V0 (~245 кбит/с)",
        kind: Kind::Mp3Best,
    },
    Preset {
        name: "MP3 — компактный",
        desc: "лучший звук → ffmpeg libmp3lame 192 кбит/с, 44.1 кГц",
        kind: Kind::Mp3Small,
    },
    Preset {
        name: "FLAC — без потерь",
        desc: "лучший звук → ffmpeg flac, сжатие без потерь (уровень 8)",
        kind: Kind::Flac,
    },
    Preset {
        name: "ALAC — без потерь (M4A)",
        desc: "лучший звук → ffmpeg alac, без потерь, для Apple-устройств",
        kind: Kind::Alac,
    },
    Preset {
        name: "Оригинал звук — без перекодирования",
        desc: "лучший звук как есть, ffmpeg не нужен, без сжатия и потерь",
        kind: Kind::Original,
    },
    Preset {
        name: "Поток m3u8 → MP4",
        desc: "страница / плеер / m3u8 → поиск потока → ffmpeg -c copy, видео MP4",
        kind: Kind::HlsMp4,
    },
    Preset {
        name: "Поток m3u8 → MP3",
        desc: "страница / плеер / m3u8 → поиск потока → MP3 (VBR V0)",
        kind: Kind::Hls,
    },
];

const KNOWN_EXT: [&str; 7] = [".mp4", ".mkv", ".webm", ".mov", ".avi", ".m4a", ".mp3"];

// ───────────────────────── ИНСТРУМЕНТЫ ─────────────────────────
fn app_dir() -> PathBuf {
    env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

fn exe_name(base: &str) -> String {
    if cfg!(windows) {
        format!("{base}.exe")
    } else {
        base.to_string()
    }
}

fn find_tool(base: &str) -> Option<String> {
    let name = exe_name(base);
    // сначала папка bin рядом с exe, потом сама папка exe, потом текущая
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

fn find_ytdlp() -> Option<Vec<String>> {
    find_tool("yt-dlp").map(|p| vec![p])
}

struct Captured {
    stdout: String,
    stderr: String,
}

fn run_capture(cmd: &[String]) -> io::Result<Captured> {
    let o = Command::new(&cmd[0]).args(&cmd[1..]).stdin(Stdio::null()).output()?;
    Ok(Captured {
        stdout: String::from_utf8_lossy(&o.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&o.stderr).into_owned(),
    })
}

fn get_encoders(ffmpeg: &str) -> HashSet<String> {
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

fn parse_duration(err: &str) -> f64 {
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

fn probe(ffmpeg: &str, src: &str) -> f64 {
    run_capture(&[ffmpeg.to_string(), "-hide_banner".into(), "-i".into(), src.to_string()])
        .map(|c| parse_duration(&c.stderr))
        .unwrap_or(0.0)
}

/// Две стратегии ffmpeg → MP3 (только звук, теги сохраняются).
fn mp3_args(kind: Kind) -> Vec<String> {
    let mut a = v(&["-map", "0:a:0", "-vn", "-map_metadata", "0", "-c:a", "libmp3lame", "-ac", "2"]);
    match kind {
        Kind::Mp3Small => a.extend(v(&["-b:a", "192k", "-ar", "44100"])),
        _ => a.extend(v(&["-q:a", "0"])),
    }
    a.extend(v(&["-id3v2_version", "3"]));
    a
}

/// Аргументы ffmpeg для стратегии: MP3 (две стратегии) или без потерь (FLAC / ALAC).
fn audio_args(kind: Kind) -> Vec<String> {
    match kind {
        Kind::Flac => v(&[
            "-map", "0:a:0", "-vn", "-map_metadata", "0", "-c:a", "flac", "-compression_level", "8",
        ]),
        Kind::Alac => v(&["-map", "0:a:0", "-vn", "-map_metadata", "0", "-c:a", "alac"]),
        _ => mp3_args(kind),
    }
}

/// Видео → MP4: пересборка без перекодирования (с запасным вариантом по звуку) или H.264.
fn video_variants(kind: Kind) -> Vec<Vec<String>> {
    let mov = v(&["-movflags", "+faststart"]);
    let base = v(&["-map", "0:v:0", "-map", "0:a?"]);
    if kind == Kind::VideoOrig {
        let mut a = base.clone();
        a.extend(v(&["-c", "copy"]));
        a.extend(mov.clone());
        let mut b = base;
        b.extend(v(&["-c:v", "copy", "-c:a", "aac", "-b:a", "192k"]));
        b.extend(mov);
        return vec![a, b];
    }
    let mut a = base;
    a.extend(v(&[
        "-vf", "scale=trunc(iw/2)*2:trunc(ih/2)*2", "-c:v", "libx264", "-preset", "medium", "-crf", "22",
        "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "192k",
    ]));
    a.extend(mov);
    vec![a]
}

// ───────────────────────── ВВОД: ПРОВОДНИК ─────────────────────────
fn run_ui(cmd: &mut Command) -> Result<Option<String>, ()> {
    let out = cmd.stdin(Stdio::null()).stderr(Stdio::null()).output().map_err(|_| ())?;
    let s = String::from_utf8_lossy(&out.stdout);
    let s = s.trim_start_matches('\u{feff}').trim().to_string();
    Ok(if s.is_empty() { None } else { Some(s) })
}

fn ui_result(r: Result<Option<String>, ()>) -> Option<String> {
    match r {
        Ok(v) => v,
        Err(_) => {
            println!("{}", paint(RED, "  ✖ Проводник недоступен, введи вручную."));
            None
        }
    }
}

fn normpath(s: &str) -> String {
    PathBuf::from(s).components().collect::<PathBuf>().to_string_lossy().into_owned()
}

fn pick_folder(initial: &str, title: &str) -> Option<String> {
    ui_result(run_ui(&mut dlg::folder(initial, title))).map(|p| normpath(&p))
}

fn pick_txt() -> Option<String> {
    ui_result(run_ui(&mut dlg::open_txt())).map(|p| normpath(&p))
}

/// Окно «Сохранить как» — сразу папка и имя файла.
fn pick_save(initial_dir: &str, ext: &str, initial_name: &str) -> Option<String> {
    ui_result(run_ui(&mut dlg::save(initial_dir, ext, initial_name))).map(|p| normpath(&p))
}

fn clipboard_text() -> String {
    for mut c in dlg::clipboards() {
        if let Ok(o) = c.stdin(Stdio::null()).stderr(Stdio::null()).output() {
            if o.status.success() {
                return String::from_utf8_lossy(&o.stdout).trim_start_matches('\u{feff}').to_string();
            }
        }
    }
    println!("{}", paint(RED, "  ✖ Проводник недоступен, введи вручную."));
    String::new()
}

fn home_dir() -> Option<String> {
    let k = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var(k).ok().filter(|s| !s.is_empty())
}

fn expand_vars(s: &str) -> String {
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

fn clean_path(s: &str) -> String {
    let mut s = s.trim().to_string();
    if let Some(r) = s.strip_prefix("& ") {
        // PowerShell при перетаскивании
        s = r.trim().to_string();
    }
    let s = s.trim_matches(|c: char| matches!(c, '"' | '\'' | '“' | '”' | '‘' | '’')).trim().to_string();
    let mut s = expand_vars(&s);
    if s == "~" || s.starts_with("~/") || s.starts_with("~\\") {
        if let Some(h) = home_dir() {
            s = format!("{}{}", h, &s[1..]);
        }
    }
    s
}

fn sanitize(name: &str) -> String {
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

fn strip_known_ext(name: &str) -> String {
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

// ───────────────────────── ОЧЕРЕДЬ ССЫЛОК ─────────────────────────
fn extract_urls(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(p) = lower[i..].find("http") {
        let s = i + p;
        let plen = if lower[s..].starts_with("https://") {
            8
        } else if lower[s..].starts_with("http://") {
            7
        } else {
            i = s + 4;
            continue;
        };
        let body = &text[s + plen..];
        let end = body
            .char_indices()
            .find(|(_, c)| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>'))
            .map(|(k, _)| k)
            .unwrap_or(body.len());
        if end > 0 {
            let url = &text[s..s + plen + end];
            out.push(url.trim_end_matches([',', ';']).to_string());
            i = s + plen + end;
        } else {
            i = s + plen;
        }
        if i >= text.len() {
            break;
        }
    }
    out
}

fn vis_len(s: &str) -> usize {
    let cs: Vec<char> = s.chars().collect();
    let mut n = 0;
    let mut i = 0;
    while i < cs.len() {
        if cs[i] == '\x1b' && i + 1 < cs.len() && cs[i + 1] == '[' {
            let mut j = i + 2;
            while j < cs.len() && (cs[j].is_ascii_digit() || cs[j] == ';' || cs[j] == '?') {
                j += 1;
            }
            if j < cs.len() && cs[j].is_ascii_alphabetic() {
                i = j + 1;
                continue;
            }
        }
        n += 1;
        i += 1;
    }
    n
}

fn ceil_div(a: usize, b: usize) -> usize {
    (a + b.max(1) - 1) / b.max(1)
}

/// Ссылки копятся в списке. Сверху одна строка-счётчик, которая обновляется на месте,
/// ниже — строки ввода с «›». true — запускать, false — выход.
struct Collector<'a> {
    urls: &'a mut Vec<String>,
    seen: HashSet<String>,
    up: usize, // сколько строк между счётчиком и курсором
    dup: usize,
}

impl<'a> Collector<'a> {
    fn header(&self) -> String {
        let mut s = format!(
            "  {} {} {}",
            paint(ACCENT, "▸"),
            paint(LIGHT, "Ссылок в списке:"),
            paintb(ACCENT, &self.urls.len().to_string())
        );
        if self.dup > 0 {
            s.push_str(&paint(DIM, &format!("   (повторы пропущены: {})", self.dup)));
        }
        s
    }

    fn refresh(&mut self) {
        let (_, rows) = term_size();
        if self.up >= rows.saturating_sub(1) {
            // счётчик уехал за экран — рисуем заново
            println!("{}", self.header());
            self.up = 1;
            return;
        }
        print!("\x1b[{}A\r{}\x1b[K\x1b[{}B\r", self.up, self.header(), self.up);
        flush();
    }

    fn say(&mut self, text: &str) {
        println!("{text}");
        let (cols, _) = term_size();
        self.up += ceil_div(vis_len(text), cols).max(1);
    }

    fn add(&mut self, found: Vec<String>) {
        let empty = found.is_empty();
        for u in found {
            if self.seen.contains(&u) {
                self.dup += 1;
                continue;
            }
            self.seen.insert(u.clone());
            self.urls.push(u);
        }
        if empty {
            self.say(&paint(RED, "  ✖ Ссылок не найдено (нужны http:// или https://)."));
        }
        self.refresh();
    }
}

fn collect_links(urls: &mut Vec<String>, pending: &[String]) -> bool {
    let seen: HashSet<String> = urls.iter().cloned().collect();
    let mut st = Collector { urls, seen, up: 1, dup: 0 };

    println!();
    hr();
    println!("{}", paint(DIM, "  Вставляй ссылки по одной или пачкой · Enter — начать · 0 — выход"));
    println!(
        "{}",
        paint(DIM, "  l — список · u — убрать последнюю · c — очистить · v — из буфера · t — из .txt")
    );
    println!("{}", st.header());
    if !pending.is_empty() {
        st.add(extract_urls(&pending.join(" ")));
    }

    loop {
        let raw = prompt("", false);
        let (cols, _) = term_size();
        st.up += ceil_div(4 + raw.chars().count(), cols).max(1);
        let low = raw.trim().to_lowercase();
        match low.as_str() {
            "0" | "q" | "й" | "quit" | "exit" => return false,
            "" => {
                if !st.urls.is_empty() {
                    return true;
                }
                st.say(&paint(RED, "  ✖ Список пуст — вставь ссылку."));
            }
            "l" | "д" => {
                if st.urls.is_empty() {
                    st.say(&paint(DIM, "    список пуст"));
                }
                let n = st.urls.len();
                let start = n.saturating_sub(15);
                let first_num = n.saturating_sub(14).max(1);
                let shown: Vec<String> = st.urls[start..].to_vec();
                for (k, u) in shown.iter().enumerate() {
                    st.say(&paint(DIM, &format!("    {}. {}", first_num + k, trunc(u, 90))));
                }
                if n > 15 {
                    st.say(&paint(DIM, &format!("    … показаны последние 15 из {n}")));
                }
            }
            "c" | "с" => {
                st.urls.clear();
                st.seen.clear();
                st.dup = 0;
                st.refresh();
            }
            "u" | "г" => {
                if let Some(last) = st.urls.pop() {
                    st.seen.remove(&last);
                    st.refresh();
                }
            }
            "v" | "м" => {
                let t = clipboard_text();
                st.add(extract_urls(&t));
            }
            "t" | "е" => {
                if let Some(p) = pick_txt() {
                    match fs::read(&p) {
                        Ok(b) => {
                            let t = String::from_utf8_lossy(&b).into_owned();
                            st.add(extract_urls(&t));
                        }
                        Err(e) => st.say(&paint(RED, &format!("  ✖ Не удалось прочитать файл: {e}"))),
                    }
                }
            }
            _ => st.add(extract_urls(&raw)),
        }
    }
}

// ───────────────────────── КУДА СОХРАНЯТЬ ─────────────────────────
const CONFIG_NAME: &str = "ytdlp_tool.json";

fn config_path() -> PathBuf {
    app_dir().join(CONFIG_NAME)
}

fn json_get_string(text: &str, key: &str) -> Option<String> {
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

fn load_out_dir() -> Option<String> {
    let t = fs::read_to_string(config_path()).ok()?;
    json_get_string(&t, "out_dir")
}

fn save_out_dir(dir: &str) {
    let _ = fs::write(config_path(), format!("{{\n  \"out_dir\": \"{}\"\n}}", json_escape(dir)));
}

/// Последняя использованная папка (из конфига), иначе «Загрузки».
fn default_dir() -> String {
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

fn resolve_dir(raw: &str) -> String {
    let c = clean_path(raw);
    let mut p = std::path::absolute(&c).unwrap_or_else(|_| PathBuf::from(&c));
    if p.is_file() {
        // вместо папки перетащили файл — берём его папку
        if let Some(par) = p.parent() {
            p = par.to_path_buf();
        }
    }
    p.to_string_lossy().into_owned()
}

/// Название видео для подсказки в окне «Сохранить как». При сбое — «video».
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

/// Папка → (для одной ссылки) имя файла. Оба вопроса всегда задаются отдельно;
/// последняя папка запоминается в конфиге рядом с программой.
fn ask_destination(ytdlp: &[String], urls: &[String], ext: &str) -> (String, String) {
    let single = urls.len() == 1;
    let default = default_dir();

    let mut folder: Option<String> = None;
    while folder.is_none() {
        let raw = prompt(&format!("Папка [Enter — {default}, o — проводник, или путь]: "), true);
        let raw = raw.trim().to_string();
        let cand: String;
        if matches!(raw.to_lowercase().as_str(), "o" | "о" | "щ") {
            match pick_folder(&default, "Куда сохранить") {
                Some(f) => cand = f,
                None => {
                    println!("{}", paint(DIM, "    выбор отменён"));
                    continue;
                }
            }
        } else {
            cand = if raw.is_empty() { default.clone() } else { resolve_dir(&raw) };
        }
        match fs::create_dir_all(&cand) {
            Ok(_) => folder = Some(cand),
            Err(e) => println!("{}", paint(RED, &format!("  ✖ Не удалось использовать папку: {e}"))),
        }
    }
    let mut folder = folder.unwrap_or_default();

    let mut name = String::new();
    if single {
        loop {
            let raw_n = prompt("Имя файла [Enter — название видео, o — проводник]: ", true);
            let raw_n = raw_n.trim().trim_matches(|c: char| c == '"' || c == '\'').to_string();
            if matches!(raw_n.to_lowercase().as_str(), "o" | "о" | "щ") {
                println!("{}", paint(DIM, "  получаю название…"));
                let title = fetch_title(ytdlp, &urls[0]);
                let p = match pick_save(&folder, ext, &title) {
                    Some(p) => p,
                    None => {
                        println!("{}", paint(DIM, "    выбор отменён"));
                        continue;
                    }
                };
                let par = Path::new(&p).parent().map(|x| x.to_string_lossy().into_owned()).unwrap_or_default();
                if let Err(e) = fs::create_dir_all(&par) {
                    println!("{}", paint(RED, &format!("  ✖ Не удалось использовать папку: {e}")));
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

// ───────────────────────── ЗАДАЧИ ─────────────────────────
#[derive(Clone)]
struct Job {
    url: String,
    out_dir: String,
    name: String,
    tmp: String,
    title: String,
    file: String,
    stage: &'static str, // wait | connect | download | encode | done
    status: &'static str, // fail | ok | cancel
    frac: f64,
    pct: f64,
    speed: f64,
    eta: f64,
    known: bool,
    note: String,
    got: f64,
    t0: Instant,
    op: &'static str,
    old: u64,
    new: u64,
    out: String,
    err: String,
}

type JobRef = Arc<Mutex<Job>>;

struct Ctx {
    preset: Preset,
    ytdlp: Vec<String>,
    ffmpeg: Option<String>,
    jobs: Vec<JobRef>,
    procs: Mutex<Vec<Arc<Mutex<Child>>>>,
    reserved: Mutex<HashSet<String>>,
    slots: Mutex<Vec<Option<JobRef>>>, // slots[i] — задача, которую сейчас ведёт поток i
}

fn make_jobs(urls: &[String], out_dir: &str, name: &str) -> Vec<JobRef> {
    let pid = std::process::id();
    urls.iter()
        .enumerate()
        .map(|(k, u)| {
            Arc::new(Mutex::new(Job {
                url: u.clone(),
                out_dir: out_dir.to_string(),
                name: if urls.len() == 1 { name.to_string() } else { String::new() },
                tmp: Path::new(out_dir).join(format!(".ytdlp_tmp_{}_{}", pid, k + 1)).to_string_lossy().into_owned(),
                title: String::new(),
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
                op: "кодирование",
                old: 0,
                new: 0,
                out: String::new(),
                err: String::new(),
            }))
        })
        .collect()
}

fn upd<F: FnOnce(&mut Job)>(job: &JobRef, f: F) {
    f(&mut lk(job));
}

fn read_lines<R: Read>(r: R, mut f: impl FnMut(&str)) {
    let mut rd = BufReader::new(r);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match rd.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => break,
            Ok(_) => {
                let text = String::from_utf8_lossy(&buf).into_owned();
                for piece in text.split(|c: char| c == '\n' || c == '\r') {
                    if !piece.is_empty() {
                        f(piece);
                    }
                }
            }
        }
    }
}

fn run_proc(
    ctx: &Ctx,
    cmd: &[String],
    mut on_line: impl FnMut(&str),
    on_err: Option<Box<dyn Fn(&str) + Send>>,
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

fn num(x: &str) -> Option<f64> {
    x.trim().parse::<f64>().ok()
}

fn dl_handler(job: JobRef, dl_w: f64) -> impl FnMut(&str) {
    move |line: &str| {
        if let Some(t) = line.strip_prefix("TITLE|") {
            upd(&job, |j| {
                j.title = t.to_string();
                j.note = "начало загрузки…".into();
            });
        } else if let Some(f) = line.strip_prefix("FILE|") {
            upd(&job, |j| j.file = f.to_string());
        } else if line.starts_with("PP|") {
            let parts: Vec<&str> = line.split('|').collect();
            if parts.len() >= 3 && parts[1].contains("Merg") && parts[2] == "started" {
                upd(&job, |j| j.note = "склейка видео и звука…".into());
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
            upd(&job, |j| j.note = "повтор подключения…".into());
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

fn normcase(p: &Path) -> String {
    let s = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().into_owned();
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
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

fn remove_quiet(path: &str) {
    let p = Path::new(path);
    if p.is_file() {
        let _ = fs::remove_file(p);
    }
}

fn last_joined(lines: &[String], n: usize) -> String {
    let start = lines.len().saturating_sub(n);
    lines[start..].join(" | ")
}

#[derive(PartialEq)]
enum Ff {
    Ok,
    Fail,
    Cancel,
}

/// Один запуск ffmpeg после скачивания.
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
        j.err = if lines.is_empty() { format!("ffmpeg: код {rc}") } else { last_joined(&lines, 2) };
    });
    Ok(Ff::Fail)
}

fn move_file(src: &str, dst: &str) -> io::Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    fs::copy(src, dst)?;
    fs::remove_file(src)
}

#[allow(dead_code)]
fn _keep_move_file() {
    let _ = move_file;
}

fn process_inner(ctx: &Ctx, job: &JobRef, out: &mut String) -> Result<(), String> {
    if ctx.preset.kind.is_hls() {
        return process_hls(ctx, job, out);
    }
    let kind = ctx.preset.kind;
    let dl_w = if kind == Kind::Original {
        1.0
    } else if kind == Kind::VideoOrig {
        0.85
    } else {
        0.5
    };
    let fmt_sel = if kind.is_video() { "bv*+ba/b" } else { "ba/b" };
    let (tmp, url, jname, out_dir) = {
        let j = lk(job);
        (j.tmp.clone(), j.url.clone(), j.name.clone(), j.out_dir.clone())
    };
    fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    upd(job, |j| {
        j.stage = "connect";
        j.note = "подключение…".into();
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
        "-o",
    ]));
    if kind.is_video() {
        cmd.push("--merge-output-format".into());
        cmd.push("mkv".into());
    }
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
                format!("yt-dlp завершился с кодом {rc}")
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

    if kind == Kind::Original {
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
        j.op = "кодирование";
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
    let variants: Vec<Vec<String>> =
        if kind.is_video() { video_variants(kind) } else { vec![audio_args(kind)] };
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

// ───────────────────────── ПОИСК ПОТОКА M3U8 ─────────────────────────
const SEARCH_TIMEOUT: u64 = 30; // сколько секунд искать ссылку на поток
const REQUEST_TIMEOUT: u64 = 20; // таймаут одного HTTP-запроса
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/151.0.0.0 Safari/537.36";
const ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
const ACCEPT_LANG: &str = "ru-RU,ru;q=0.9,en-US;q=0.8,en;q=0.7";

fn forbidden(c: char) -> bool {
    c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>')
}

/// https?://[^\s"'<>]+?\.m3u8(?:\?[^\s"'<>]*)?  — первое совпадение.
fn find_m3u8(text: &str) -> Option<String> {
    let mut from = 0;
    while let Some(p) = text[from..].find("http") {
        let s = from + p;
        let rest = &text[s..];
        let plen = if rest.starts_with("https://") {
            8
        } else if rest.starts_with("http://") {
            7
        } else {
            from = s + 4;
            continue;
        };
        let body = &text[s + plen..];
        let run_end = body.char_indices().find(|(_, c)| forbidden(*c)).map(|(i, _)| i).unwrap_or(body.len());
        let run = &body[..run_end];
        if let Some(k) = run.match_indices(".m3u8").map(|(i, _)| i).find(|&i| i >= 1) {
            let mut end = s + plen + k + 5;
            if text[end..].starts_with('?') {
                let q = &text[end + 1..];
                let qe = q.char_indices().find(|(_, c)| forbidden(*c)).map(|(i, _)| i).unwrap_or(q.len());
                end += 1 + qe;
            }
            return Some(text[s..end].to_string());
        }
        from = s + 4;
    }
    None
}

fn html_unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&#39;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

/// Атрибуты тега от позиции k до '>' → (атрибуты, позиция после '>').
fn parse_attrs(html: &str, mut k: usize) -> (Vec<(String, String)>, usize) {
    let b = html.as_bytes();
    let mut attrs = Vec::new();
    loop {
        while k < b.len() && (b[k].is_ascii_whitespace() || b[k] == b'/') {
            k += 1;
        }
        if k >= b.len() {
            return (attrs, b.len());
        }
        if b[k] == b'>' {
            return (attrs, k + 1);
        }
        let ns = k;
        while k < b.len() && !b[k].is_ascii_whitespace() && !matches!(b[k], b'=' | b'>' | b'/') {
            k += 1;
        }
        if k == ns {
            k += 1;
            continue;
        }
        let name = html[ns..k].to_ascii_lowercase();
        while k < b.len() && b[k].is_ascii_whitespace() {
            k += 1;
        }
        let mut val = String::new();
        if k < b.len() && b[k] == b'=' {
            k += 1;
            while k < b.len() && b[k].is_ascii_whitespace() {
                k += 1;
            }
            if k < b.len() && (b[k] == b'"' || b[k] == b'\'') {
                let q = b[k];
                k += 1;
                let vs = k;
                while k < b.len() && b[k] != q {
                    k += 1;
                }
                val = html[vs..k].to_string();
                if k < b.len() {
                    k += 1;
                }
            } else {
                let vs = k;
                while k < b.len() && !b[k].is_ascii_whitespace() && b[k] != b'>' {
                    k += 1;
                }
                val = html[vs..k].to_string();
            }
        }
        attrs.push((name, html_unescape(&val)));
    }
}

/// src у iframe / embed / video (скрипты, стили и комментарии пропускаются, как в html.parser).
fn extract_embeds(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let lb = lower.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < lb.len() {
        if lb[i] != b'<' {
            i += 1;
            continue;
        }
        if lower[i..].starts_with("<!--") {
            i = lower[i + 4..].find("-->").map(|k| i + 4 + k + 3).unwrap_or(lb.len());
            continue;
        }
        let mut j = i + 1;
        while j < lb.len() && lb[j].is_ascii_alphanumeric() {
            j += 1;
        }
        let name = &lower[i + 1..j];
        if name.is_empty() {
            i += 1;
            continue;
        }
        if name == "script" || name == "style" {
            let close = format!("</{name}");
            i = lower[j..].find(&close).map(|k| j + k).unwrap_or(lb.len());
            if i == j {
                i += 1;
            }
            continue;
        }
        let (attrs, end) = parse_attrs(html, j);
        if matches!(name, "iframe" | "embed" | "video") {
            if let Some((_, src)) = attrs.iter().find(|(k, _)| k == "src") {
                if !src.is_empty() {
                    out.push(src.clone());
                }
            }
        }
        i = end.max(i + 1);
    }
    out
}

fn extract_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let a = lower.find("<title")?;
    let gt = lower[a..].find('>')? + a + 1;
    let e = lower[gt..].find("</title")? + gt;
    let t = html_unescape(&html[gt..e]);
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

fn http_get(agent: &ureq::Agent, u: &str) -> Result<String, String> {
    let resp = agent
        .get(u)
        .set("User-Agent", UA)
        .set("Accept", ACCEPT)
        .set("Accept-Language", ACCEPT_LANG)
        .call()
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    resp.into_reader().take(20_000_000).read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn sleep_cancelable(ms: u64) {
    let st = Instant::now();
    while st.elapsed() < Duration::from_millis(ms) && !cancelled() {
        thread::sleep(Duration::from_millis(50));
    }
}

/// Ищет ссылку на m3u8 в течение SEARCH_TIMEOUT секунд. Возвращает (ссылка | ошибка, заголовок страницы).
fn find_stream_url(job: &JobRef, start: &str) -> (Result<String, String>, String) {
    // Если уже передали прямой m3u8 — не ищем
    if start.to_lowercase().contains(".m3u8") {
        return (Ok(start.to_string()), String::new());
    }
    let agent = ureq::AgentBuilder::new().timeout(Duration::from_secs(REQUEST_TIMEOUT)).build();
    let end = Instant::now() + Duration::from_secs(SEARCH_TIMEOUT);
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(start.to_string());
    let mut title = String::new();
    let mut last_err = String::new();

    while Instant::now() < end && !cancelled() {
        let cur = match queue.pop_front() {
            Some(c) => c,
            None => break,
        };
        if !visited.insert(cur.clone()) {
            continue;
        }
        upd(job, |j| j.note = format!("поиск потока: {}", trunc(&cur, 30)));
        let text = match http_get(&agent, &cur) {
            Ok(t) => t,
            Err(e) => {
                last_err = e;
                continue;
            }
        };
        if title.is_empty() {
            if let Some(t) = extract_title(&text) {
                title = t;
            }
        }
        // 1. Прямые m3u8 в тексте
        if let Some(m) = find_m3u8(&text) {
            return (Ok(m), title);
        }
        // 2. iframe/embed/video — в очередь
        if let Ok(base) = url::Url::parse(&cur) {
            for src in extract_embeds(&text) {
                if let Ok(abs) = base.join(&src) {
                    let abs = abs.to_string();
                    if !visited.contains(&abs) {
                        queue.push_back(abs);
                    }
                }
            }
        }
        sleep_cancelable(1000);
    }
    let mut msg = format!("За {SEARCH_TIMEOUT} сек. ссылка на m3u8 не найдена.");
    if !last_err.is_empty() {
        msg.push_str(&format!(" Последняя ошибка: {last_err}"));
    }
    (Err(msg), title)
}

/// Режим «Поток m3u8»: поиск потока на странице → ffmpeg → MP3.
fn process_hls(ctx: &Ctx, job: &JobRef, out: &mut String) -> Result<(), String> {
    let (start, jname, out_dir) = {
        let j = lk(job);
        (j.url.clone(), j.name.clone(), j.out_dir.clone())
    };
    let ff = ctx.ffmpeg.clone().ok_or_else(|| "ffmpeg не найден".to_string())?;
    upd(job, |j| {
        j.stage = "connect";
        j.note = "поиск потока…".into();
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
        j.op = "загрузка";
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

    // длительность (для процента) — у VOD-плейлистов ffmpeg её сообщает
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

fn worker(ctx: &Ctx, q: &Mutex<VecDeque<JobRef>>, slot: usize) {
    while !cancelled() {
        let job = match lk(q).pop_front() {
            Some(j) => j,
            None => return,
        };
        lk(&ctx.slots)[slot] = Some(job.clone());
        process_job(ctx, &job);
    }
}

// ───────────────────────── ПРОГРЕСС ─────────────────────────
const SPIN: &str = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏";

/// Полоса заполняется из пустоты: незаполненная часть — просто пробелы.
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

/// Бегающий туда-сюда блок: видно, что процесс жив, пока нет реального процента.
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

/// Строка одного потока: свой бар, статус, скорость, ETA, название.
fn job_line(j: &Job, cols: usize, tick: u64, num: usize) -> String {
    let bar_w = (cols / 4).min(30).max(10);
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
            tail = " готово".to_string();
        } else if j.status == "cancel" {
            bar = " ".repeat(bar_w);
            tail = " отменено".to_string();
        } else {
            bar = " ".repeat(bar_w);
            tail = " ✖ ошибка".to_string();
            color = RED;
        }
    } else if !j.note.is_empty() || !j.known {
        // прогресс ещё не известен — анимация вместо застывшей полосы
        bar = indet_bar(bar_w, tick);
        let label = if !j.note.is_empty() {
            j.note.clone()
        } else if stage == "encode" {
            format!("{}…", j.op)
        } else if stage == "download" {
            "скачивание…".to_string()
        } else {
            "подключение…".to_string()
        };
        let extra = if stage == "download" && j.got > 0.0 { format!("  {}", human_size(j.got)) } else { String::new() };
        tail = format!(" {sp} {label}{extra}  {}", fmt_time(j.t0.elapsed().as_secs_f64()));
    } else {
        bar = bar_str(j.pct, bar_w);
        let lab = if stage == "download" {
            "скач."
        } else if j.op == "загрузка" {
            "загр."
        } else {
            "кодир."
        };
        let spd = if stage == "download" {
            if j.speed > 0.0 { format!("{}/с", human_size(j.speed)) } else { String::new() }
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

/// По строке на каждый поток; при нескольких ссылках внизу — общий итог (без второго бара).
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
            paint(DIM, "Всего"),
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

fn run_batch(ctx: &Arc<Ctx>, workers: usize) -> (bool, f64) {
    let q: Arc<Mutex<VecDeque<JobRef>>> = Arc::new(Mutex::new(ctx.jobs.iter().cloned().collect()));
    *lk(&ctx.slots) = vec![None; workers];
    CANCEL.store(false, Ordering::SeqCst);
    BATCH.store(true, Ordering::SeqCst);

    let started = Instant::now();
    let mut was_cancelled = false;
    let h = block_lines(ctx, started, workers).len();
    print!("\x1b[?25l{}", "\n".repeat(h));
    flush();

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

// ───────────────────────── СЕССИЯ ─────────────────────────
fn summary(ctx: &Ctx, was_cancelled: bool, took: f64, workers: usize) {
    let jobs: Vec<Job> = ctx.jobs.iter().map(|j| lk(j).clone()).collect();
    let ok: Vec<&Job> = jobs.iter().filter(|j| j.status == "ok").collect();
    let fail: Vec<&Job> = jobs.iter().filter(|j| j.status == "fail").collect();
    let not_done = jobs.len() - ok.len() - fail.len();
    println!();
    hr();
    println!(
        "{}  за {}{}",
        paintb(ACCENT, "  Итог"),
        fmt_time(took),
        paint(DIM, &format!("   (потоков: {workers})"))
    );
    println!(
        "    готово: {}   ошибок: {}{}{}",
        ok.len(),
        fail.len(),
        if not_done > 0 { format!("   не обработано: {not_done}") } else { String::new() },
        if was_cancelled { "   (прервано)" } else { "" }
    );
    if !ok.is_empty() {
        let total: u64 = ok.iter().map(|j| j.new).sum();
        println!("    общий размер: {}", paintb(LIGHT, &human_size(total as f64)));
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
            println!("{}", paint(DIM, &format!("    … и ещё {}", ok.len() - 10)));
        }
    }
    for j in fail.iter().take(5) {
        let t = if j.title.is_empty() { &j.url } else { &j.title };
        println!("{}{}", paint(RED, "  ✖ "), trunc(t, 80));
        let e = if j.err.is_empty() { "неизвестная ошибка".to_string() } else { j.err.clone() };
        println!("{}", paint(YELLOW, &format!("    {}", trunc(&e, 220))));
    }
    if fail.len() > 5 {
        println!("{}", paint(DIM, &format!("    … и ещё ошибок: {}", fail.len() - 5)));
    }
    if was_cancelled {
        println!("{}", paint(DIM, "    Незавершённые временные файлы удалены."));
    }
}

fn print_choice(preset: &Preset, n: usize, dest: Option<(&str, &str)>) {
    println!(
        "  {} Стратегия  {}{}",
        paint(ACCENT, "▸"),
        paint(LIGHT, preset.name),
        paint(DIM, &format!("   ссылок: {n}"))
    );
    println!("  {} Формат     {}", paint(ACCENT, "▸"), paint(LIGHT, preset.kind.fmt_name()));
    match preset.kind {
        Kind::Flac | Kind::Alac => println!(
            "{}",
            paint(DIM, "  Без потерь относительно скачанного звука (из lossy-источника качество не вырастет)")
        ),
        Kind::VideoOrig => println!(
            "{}",
            paint(DIM, "  Видео и звук не перекодируются, только пересборка в MP4 (если звук не подходит — он станет AAC)")
        ),
        Kind::VideoH264 => println!("{}", paint(DIM, "  Перекодирование: H.264 CRF 22, звук AAC 192k")),
        Kind::Original => println!("{}", paint(DIM, "  Файл сохраняется как скачан: без ffmpeg и перекодирования")),
        _ => {}
    }
    if preset.kind.is_hls() {
        println!(
            "{}",
            paint(DIM, &format!("  Ссылка — страница, плеер или прямой m3u8 · поиск потока до {SEARCH_TIMEOUT} с"))
        );
    }
    if let Some((folder, name)) = dest {
        let extra = if name.is_empty() { String::new() } else { format!("  ·  {name}") };
        println!("  {} Папка      {}{}", paint(ACCENT, "▸"), paint(LIGHT, folder), paint(DIM, &extra));
    }
}

fn session(ytdlp: &[String], ffmpeg: &Option<String>, encoders: &HashSet<String>, preseed: Vec<String>) {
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
        let preset = match menu("Стратегия:", &items, true) {
            Some(i) => avail[i],
            None => continue,
        };

        clear_screen();
        show_header();
        print_choice(&preset, urls.len(), None);
        let (out_dir, name) = ask_destination(ytdlp, &urls, preset.kind.ext());

        clear_screen();
        show_header();
        print_choice(&preset, urls.len(), Some((&out_dir, &name)));
        if urls.len() > 1 {
            let what = if preset.kind.is_hls() { "заголовок страницы (или output)" } else { "название видео" };
            println!("{}", paint(DIM, &format!("  Имена файлов: {what}")));
        }

        let workers = urls.len().min(4);
        let jobs = make_jobs(&urls, &out_dir, &name);
        println!("{}", paint(DIM, &format!("  Потоков: {workers}   (Ctrl+C — отмена)")));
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
        let again = prompt("Enter — ещё ссылки, q — выход: ", true).trim().to_lowercase();
        if matches!(again.as_str(), "q" | "quit" | "exit" | "й") {
            return;
        }
        urls.clear();
    }
}

// ───────────────────────── MAIN ─────────────────────────
fn real_main() {
    print!("\x1b]0;YT-DLP TOOL\x07");
    show_header();

    let ytdlp = match find_ytdlp() {
        Some(y) => y,
        None => {
            println!("{}", paint(RED, "  ✖ yt-dlp не найден."));
            println!("    Положи {} в папку bin рядом с программой: {}", exe_name("yt-dlp"), app_dir().join("bin").display());
            println!("    или добавь yt-dlp в PATH.");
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
            println!("{}", paint(RED, &format!("  ✖ Не удалось запустить yt-dlp: {e}")));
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
                    println!("{}", paint(YELLOW, &format!("  В этой сборке ffmpeg нет кодера {enc} — {what} недоступен.")));
                }
            }
            e
        }
        None => {
            println!("{}", paint(YELLOW, "  ffmpeg не найден — доступна только стратегия «Оригинал»."));
            println!(
                "{}",
                paint(YELLOW, &format!("  Положи {} в папку bin рядом с программой или добавь в PATH.", exe_name("ffmpeg")))
            );
            HashSet::new()
        }
    };
    hr();

    let preseed: Vec<String> = env::args().skip(1).collect();
    session(&ytdlp, &ffmpeg, &encoders, preseed);
}

fn main() {
    plat::enable_vt();
    plat::install_ctrlc();
    let _ = std::panic::catch_unwind(real_main);
    print!("\x1b[?25h");
    print!("\n  Нажми Enter, чтобы закрыть окно...");
    flush();
    let mut s = String::new();
    let _ = io::stdin().read_line(&mut s);
}