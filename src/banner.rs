// ------------------------- BANNER -------------------------
// ASCII logo with a gradient (colors taken from the reference screenshot).

use crate::ui::{paint, DIM};

pub type Rgb = (i32, i32, i32);

pub const TEXT: &str = "YT-DLP";
const SCALE_X: usize = 2;
const SCALE_Y: usize = 1;

// red at the top -> pale pink at the bottom
pub const STOPS: [Rgb; 3] = [(254, 70, 70), (230, 105, 108), (206, 140, 146)];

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

pub fn gradient(t: f64) -> Rgb {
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

pub fn show_header() {
    println!();
    println!("{}", render(TEXT));
    println!("{}", paint(DIM, "   loader · presets · link queue"));
    println!();
}
