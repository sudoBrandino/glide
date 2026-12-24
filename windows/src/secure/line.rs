//! What the line at the top of the secure screen says, and the code there during set-up. `win::line` draws both.

fn sentence(name: &str) -> String {
    format!("\u{201C}{name}\u{201D} is controlling this screen through Glide")
}

/// The whole sentence, with a name so short that it fits in `room`: whoever sits at the PC has to see what happens, not
/// only who does it, and the other computer chooses its name. `least`: so many of its letters have to be left. `width`: how
/// wide a text gets. None: not in this size.
pub fn fit(name: &str, least: usize, room: i32, width: impl Fn(&str) -> i32) -> Option<String> {
    let fits = |s: String| Some(s).filter(|s| width(s) <= room);
    let len = name.chars().count();
    fits(sentence(name)).or_else(|| (least..len).rev().find_map(|n| fits(shortened(name, n))))
}

/// For the smallest size, when even that is too wide: the sentence matters more than the name.
pub fn shortest() -> String {
    shortened("", 0)
}

fn shortened(name: &str, n: usize) -> String {
    let start: String = name.chars().take(n).collect();
    sentence(&format!("{}\u{2026}", start.trim_end()))
}

/// The name as the line shows it, or less of it.
pub fn name_in(line: &str) -> &str {
    line.strip_prefix('\u{201C}').and_then(|l| l.split_once("\u{201D} is controlling")).map_or("", |(name, _)| name)
}

/// During set-up, on the Ctrl+Alt+Del screen: who asks, and the code on a row of its own, so that no name can look like
/// one.
pub fn code_rows(name: &str, code: u32) -> [String; 3] {
    [format!("Glide: \u{201C}{name}\u{201D}"), code_text(code), "Is it the same code there? Answer there, then press Esc here.".into()]
}

/// As the viewer writes it.
pub fn code_text(code: u32) -> String {
    format!("{:03} {:03}", code / 1000, code % 1000)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_has_its_own_row() {
        assert_eq!(code_rows("Mac 123 456", 7_005), ["Glide: \u{201C}Mac 123 456\u{201D}", "007 005", "Is it the same code there? Answer there, then press Esc here."].map(String::from));
    }

    #[test]
    fn the_name_in_the_line() {
        for name in ["Studio Mac", "", "\u{201D} is controlling"] {
            assert!(name.starts_with(name_in(&sentence(name))));
        }
        assert_eq!(name_in(&fit(&"W".repeat(32), 3, 760, |s| width(s, 2)).unwrap()), "WWW\u{2026}");
    }

    /// About what Segoe UI has, for letters of 16 at 100 %: Chinese signs are twice as wide.
    fn width(s: &str, scale: i32) -> i32 {
        s.chars().map(|c| if c as u32 >= 0x2E80 { 16 } else { 8 }).sum::<i32>() * scale
    }

    #[test]
    fn the_whole_sentence_is_there_whatever_the_name() {
        let end = "\u{201D} is controlling this screen through Glide";
        let (wide, long) = ("\u{9F8D}".repeat(32), "W".repeat(32));
        for (what, name, room, scale, left) in [
            ("an ordinary one", "Studio Mac", 1880, 1, "Studio Mac"),
            ("32 wide signs on a large display", &wide, 1880, 1, &wide),
            ("wide signs on a small display", &wide, 640, 1, "\u{9F8D}\u{9F8D}\u{9F8D}"),
            ("a small display at 200 %", &long, 984, 2, "WWW"),
        ] {
            let text = fit(name, 3, room, |s| width(s, scale)).unwrap();
            assert!(width(&text, scale) <= room && text.ends_with(end) && text.starts_with(&format!("\u{201C}{left}")), "{what}: {text}");
            assert_eq!(text == sentence(name), name == left, "{what}: {text}");
        }
        // As long as it can be.
        let text = fit(&long, 3, 500, |s| width(s, 1)).unwrap();
        assert!(text.contains('\u{2026}') && width(&text, 1) + 8 > 500, "{text}");
        // Not at any price: then the letters have to be smaller.
        assert_eq!(fit(&wide, 3, 720, |s| width(s, 2)), None);
        assert!(fit(&wide, 1, 760, |s| width(s, 2)).is_some_and(|s| s.contains("\u{9F8D}\u{2026}")));
        assert!(shortest().ends_with(end) && shortest().chars().count() < 50);
        assert_eq!(fit("My Mac at home", 3, 424, |s| width(s, 1)).unwrap(), format!("\u{201C}My Mac at\u{2026}{end}"), "no gap before the dots");
    }
}
