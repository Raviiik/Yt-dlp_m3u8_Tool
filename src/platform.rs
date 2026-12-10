// ------------------------- PLATFORM -------------------------
// Console (VT mode, terminal size, input flush) and Ctrl+C handling.

use std::sync::atomic::{AtomicBool, Ordering};

pub static CANCEL: AtomicBool = AtomicBool::new(false);
pub static BATCH: AtomicBool = AtomicBool::new(false);
pub const INT_MSG: &str = "\x1b[?25h\n  Interrupted.\n";

/// true - the process should exit (Ctrl+C outside of a batch).
pub fn on_interrupt() -> bool {
    if BATCH.load(Ordering::SeqCst) {
        CANCEL.store(true, Ordering::SeqCst);
        false
    } else {
        true
    }
}

pub fn cancelled() -> bool {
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

pub use plat::{enable_vt, flush_input, install_ctrlc};

pub fn term_size() -> (usize, usize) {
    plat::term_size().unwrap_or((80, 20))
}
