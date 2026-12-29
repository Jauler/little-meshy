//! Draws invites as QR codes, for the web page and for terminals.

use qrcodegen::{DataTooLong, QrCode, QrCodeEcc};
use serde::{Deserialize, Serialize};

/// The app opens links that start like this
const LINK: &str = "meshy://join/";
/// Without enough space around it, cameras don't find the code
const MARGIN: i32 = 4;

/// A QR code as the path of an SVG image
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct Drawing {
    /// Width and height, including the margin
    pub size: i32,
    pub path: String,
}

fn code(token: &str) -> Result<QrCode, DataTooLong> {
    QrCode::encode_text(&format!("{LINK}{token}"), QrCodeEcc::Medium)
}

pub fn draw(token: &str) -> Result<Drawing, DataTooLong> {
    let code = code(token)?;
    let mut path = String::new();
    for y in 0..code.size() {
        // Whole stretches, as thin lines can show between single squares
        let mut x = 0;
        while x < code.size() {
            let start = x;
            while code.get_module(x, y) {
                x += 1;
            }
            let width = x - start;
            if width > 0 {
                let (left, top) = (start + MARGIN, y + MARGIN);
                path += &format!("M{left} {top}h{width}v1h-{width}z");
            }
            x += 1;
        }
    }
    Ok(Drawing {
        size: code.size() + 2 * MARGIN,
        path,
    })
}

/// Two rows per line. Sets both colours, as terminals can be light or dark.
pub fn for_terminal(token: &str) -> Result<String, DataTooLong> {
    let code = code(token)?;
    let mut text = String::new();
    for y in (-MARGIN..code.size() + MARGIN).step_by(2) {
        text += "\x1b[30;107m";
        for x in -MARGIN..code.size() + MARGIN {
            text.push(match (code.get_module(x, y), code.get_module(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            });
        }
        text += "\x1b[0m\n";
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads a drawing back into rows of squares
    fn squares(drawing: &Drawing) -> Vec<Vec<bool>> {
        let size = drawing.size as usize;
        let mut rows = vec![vec![false; size]; size];
        for stretch in drawing.path.split_terminator('z') {
            let numbers = stretch.split(|c: char| !c.is_ascii_digit());
            let numbers: Vec<usize> = numbers.filter_map(|n| n.parse().ok()).collect();
            let [x, y, width, ..] = numbers[..] else {
                panic!("{stretch}")
            };
            rows[y][x..x + width].fill(true);
        }
        rows
    }

    #[test]
    fn both_drawings_show_the_code() {
        let token = "x".repeat(110);
        let code = code(&token).unwrap();
        let drawing = draw(&token).unwrap();
        let rows = squares(&drawing);
        let text = for_terminal(&token).unwrap();
        let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
        for y in 0..drawing.size {
            for x in 0..drawing.size {
                let dark = code.get_module(x - MARGIN, y - MARGIN);
                assert_eq!(rows[y as usize][x as usize], dark, "{x} {y}");
                // After the colours
                let half = lines[y as usize / 2][x as usize + 9];
                let shown = if y % 2 == 0 { "█▀" } else { "█▄" };
                assert_eq!(shown.contains(half), dark, "{x} {y}");
            }
        }
    }
}
