//! Names of received files. The sender isn't trusted with them.

/// In bytes. File systems allow 255, and a number may be added.
const LONGEST: usize = 200;

/// Only the name itself, visible, and without anything that could mislead
pub fn clean(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let name: String = name.chars().filter(|c| !is_invisible(*c)).collect();
    // A dot at the start would hide it
    let name = name
        .trim_end()
        .trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    if name.is_empty() {
        return "file".into();
    }
    let (stem, ending) = split(name);
    let ending = if ending.len() > LONGEST / 2 {
        ""
    } else {
        ending
    };
    let mut end = stem.len().min(LONGEST - ending.len());
    while !stem.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{ending}", &stem[..end])
}

/// Also those that change the direction of text, so "gpj.exe" can't look like "exe.jpg"
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
}

/// "photo (2).jpg", for when "photo.jpg" exists. 0 is the name itself.
pub fn numbered(name: &str, number: u32) -> String {
    if number == 0 {
        return name.into();
    }
    let (stem, ending) = split(name);
    format!("{stem} ({number}){ending}")
}

/// The ending includes the dot
fn split(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_cleaned() {
        for (from, to) in [
            ("photo.jpg", "photo.jpg"),
            ("Kęstučio nuotrauka 🙂.jpg", "Kęstučio nuotrauka 🙂.jpg"),
            ("../../etc/passwd", "passwd"),
            ("C:\\Temp\\a.txt", "a.txt"),
            (".bashrc", "bashrc"),
            (" . .a", "a"),
            ("a\nb\0.txt", "ab.txt"),
            ("a\u{202e}gpj.exe", "agpj.exe"),
            ("..", "file"),
            ("folder/", "file"),
            ("", "file"),
        ] {
            assert_eq!(clean(from), to, "{from:?}");
        }
    }

    #[test]
    fn long_names_keep_their_ending() {
        let long = clean(&format!("{}.jpg", "ū".repeat(200)));
        assert!(long.len() <= LONGEST && long.ends_with("ū.jpg"), "{long}");
        assert_eq!(clean(&format!("a.{}", "b".repeat(500))), "a");
    }

    #[test]
    fn numbers_come_before_the_ending() {
        assert_eq!(numbered("photo.jpg", 0), "photo.jpg");
        assert_eq!(numbered("photo.jpg", 2), "photo (2).jpg");
        assert_eq!(numbered("README", 1), "README (1)");
    }
}
