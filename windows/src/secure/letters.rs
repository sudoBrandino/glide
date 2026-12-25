//! Glide's own letters for what the person at the PC has to be able to rely on. Every program can add fonts for the whole
//! session and take Windows' own away, and then a "Segoe UI" of its own shows other digits, also on the protected desktop. So
//! the font is built in, and it gets a random name each time: Windows finds fonts by name only, and nobody else knows this
//! one. `win::letters` hands it to Windows.

use skrifa::{FontRef, MetadataProvider};

/// Inter, SIL Open Font License 1.1 (brand/fonts/Inter-OFL.txt).
pub const REGULAR: &[u8] = include_bytes!("../../assets/fonts/Inter-400.ttf");
pub const STRONG: &[u8] = include_bytes!("../../assets/fonts/Inter-600.ttf");

/// A name with the letters that Glide's font has: Latin, Greek and Cyrillic ones. For the others Windows would take a font of
/// the session, which any program can have made, and lay out its letters with it, in a process that runs as SYSTEM.
pub fn readable(name: &str) -> String {
    let map = FontRef::new(STRONG).ok().map(|f| f.charmap());
    let there = |c: char| !c.is_control() && map.as_ref().is_some_and(|m| m.map(c).is_some_and(|g| g.to_u32() != 0));
    // What only joins or changes the signs beside it: with those gone, it is nothing. A stack of marks would reach into the
    // row with the code.
    let joins = |c: &char| matches!(c, '\u{0300}'..='\u{036F}' | '\u{0483}'..='\u{0489}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}' | '\u{20D0}'..='\u{20FF}' | '\u{FE20}'..='\u{FE2F}' | '\u{200B}'..='\u{200F}' | '\u{2060}'..='\u{2064}' | '\u{FE00}'..='\u{FE0F}' | '\u{1F3FB}'..='\u{1F3FF}');
    name.chars().filter(|c| !joins(c)).map(|c| if there(c) { c } else { MISSING }).collect()
}

/// In place of a letter that isn't there. The font has no box.
pub const MISSING: char = '\u{2022}';

/// The font as a family of its own with this name. None: it isn't a font as we have them.
pub fn rename(font: &[u8], family: &str) -> Option<Vec<u8>> {
    let u16_at = |at: usize| Some(u16::from_be_bytes(font.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_be_bytes(font.get(at..at + 4)?.try_into().ok()?) as usize);
    let n = u16_at(4)? as usize;
    let mut out = font.get(..12 + 16 * n)?.to_vec();
    let (mut head, mut named) = (None, false);
    for i in 0..n {
        let entry = 12 + 16 * i;
        let tag = font.get(entry..entry + 4)?;
        let (from, len) = (u32_at(entry + 8)?, u32_at(entry + 12)?);
        let mut table = font.get(from..from.checked_add(len)?)?.to_vec();
        if tag == b"name" {
            (table, named) = (names(family), true);
        }
        if tag == b"head" {
            // The sum of the whole file, which comes last.
            table.get_mut(8..12)?.fill(0);
            head = Some(out.len());
        }
        let (at, len) = (out.len() as u32, table.len() as u32);
        table.resize(table.len().next_multiple_of(4), 0);
        out[entry + 4..entry + 8].copy_from_slice(&sum(&table).to_be_bytes());
        out[entry + 8..entry + 12].copy_from_slice(&at.to_be_bytes());
        out[entry + 12..entry + 16].copy_from_slice(&len.to_be_bytes());
        out.extend(table);
    }
    let (head, all) = (head.filter(|_| named)?, sum(&out));
    out[head + 8..head + 12].copy_from_slice(&0xB1B0_AFBAu32.wrapping_sub(all).to_be_bytes());
    Some(out)
}

fn sum(b: &[u8]) -> u32 {
    b.chunks_exact(4).fold(0, |s, w| s.wrapping_add(u32::from_be_bytes([w[0], w[1], w[2], w[3]])))
}

/// The table with the names: family, style, a name for this one file, both together, and one for printers.
fn names(family: &str) -> Vec<u8> {
    let texts = [(1u16, family), (2, "Regular"), (3, family), (4, family), (6, family)];
    let start = 6 + 12 * texts.len();
    let (mut table, mut strings) = (vec![], vec![]);
    for n in [0, texts.len() as u16, start as u16] {
        table.extend(n.to_be_bytes());
    }
    for (id, text) in texts {
        let text: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        // Windows, Unicode, American English.
        for n in [3, 1, 0x409, id, text.len() as u16, strings.len() as u16] {
            table.extend(n.to_be_bytes());
        }
        strings.extend(text);
    }
    table.extend(strings);
    table
}

#[cfg(test)]
mod tests {
    use super::*;
    use skrifa::string::StringId;

    #[test]
    fn a_font_with_another_name() {
        for font in [REGULAR, STRONG] {
            let new = rename(font, "G0123456789abcdef").unwrap();
            assert_eq!(sum(&new), 0xB1B0_AFBA, "the sum of the file");
            let (old, new) = (FontRef::new(font).unwrap(), FontRef::new(&new).unwrap());
            for id in [StringId::FAMILY_NAME, StringId::FULL_NAME, StringId::POSTSCRIPT_NAME, StringId::UNIQUE_ID] {
                let all: Vec<String> = new.localized_strings(id).map(|s| s.to_string()).collect();
                assert_eq!(all, ["G0123456789abcdef"]);
            }
            // Everything else is as it was.
            for t in old.table_directory().table_records().iter().map(|r| r.tag()) {
                let (a, b) = (old.table_data(t).unwrap(), new.table_data(t).unwrap());
                match &t.to_be_bytes() {
                    b"name" => {}
                    b"head" => assert_eq!((&a.as_bytes()[..8], &a.as_bytes()[12..]), (&b.as_bytes()[..8], &b.as_bytes()[12..])),
                    _ => assert_eq!(a.as_bytes(), b.as_bytes(), "{t}"),
                }
            }
        }
    }

    /// Everything that Glide itself writes on the secure screen.
    #[test]
    fn it_has_the_letters_of_our_own_sentences() {
        let rows = super::super::line::code_rows("", 1_234);
        let text: String = rows.iter().chain([&super::super::line::shortest()]).map(|s| s.to_string()).chain(["0123456789".into()]).collect();
        for font in [REGULAR, STRONG] {
            let map = FontRef::new(font).unwrap().charmap();
            assert!(text.chars().all(|c| map.map(c).is_some_and(|g| g.to_u32() != 0)), "{text}");
        }
    }

    #[test]
    fn a_name_has_only_letters_that_are_there() {
        for (name, shown) in [
            ("Kim's MacBook Pro (2)", "Kim's MacBook Pro (2)"),
            ("J\u{F6}rg \u{2013} B\u{FC}ro & K\u{FC}che", "J\u{F6}rg \u{2013} B\u{FC}ro & K\u{FC}che"),
            ("\u{39A}\u{3AF}\u{3BC} \u{418}\u{432}\u{430}\u{43D}", "\u{39A}\u{3AF}\u{3BC} \u{418}\u{432}\u{430}\u{43D}"),
            // Hebrew, Chinese, Thai, a whole family, and a hand with a colour.
            ("\u{5D2}\u{5D5}\u{5DF} Mac", "\u{2022}\u{2022}\u{2022} Mac"),
            ("\u{9F8D}", "\u{2022}"),
            ("\u{E01}\u{E33}", "\u{2022}\u{2022}"),
            ("\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} home", "\u{2022}\u{2022}\u{2022} home"),
            ("\u{1F44B}\u{1F3FD}", "\u{2022}"),
            ("a\nb\0", "a\u{2022}b\u{2022}"),
            // Marks above and below: as many as fit in a name, and one that belongs there.
            ("Mac\u{30A}\u{30A}\u{30A}\u{316}\u{316}\u{489} 2", "Mac 2"),
            ("Jo\u{308}rg", "Jorg"),
            ("", ""),
        ] {
            assert_eq!(readable(name), shown, "{name}");
        }
        // Whatever comes in, Windows finds every letter in both fonts.
        let all: String = (1..=0x1FFFF).filter_map(char::from_u32).collect();
        let left: std::collections::BTreeSet<char> = readable(&all).chars().collect();
        for font in [REGULAR, STRONG] {
            let map = FontRef::new(font).unwrap().charmap();
            assert!(left.len() > 1000 && left.iter().all(|c| map.map(*c).is_some_and(|g| g.to_u32() != 0)));
            // Each has a place of its own in the row: none is drawn over the one before.
            let widths = FontRef::new(font).unwrap().glyph_metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
            let none: Vec<char> = left.iter().copied().filter(|c| widths.advance_width(map.map(*c).unwrap()).unwrap() <= 0.0).collect();
            assert!(none.is_empty(), "{none:?}");
        }
    }

    #[test]
    fn what_is_no_font() {
        for bad in [&[][..], &[0; 12], &[0xFF; 64], &REGULAR[..200], &REGULAR[..REGULAR.len() - 5000]] {
            assert_eq!(rename(bad, "x"), None);
        }
    }
}
