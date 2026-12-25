//! Right-to-left text for egui, which places the words of a line from left to right as they are
//! stored. Each word of Arabic or Hebrew is shaped and drawn correctly; only the order of the words
//! is wrong. [`visual`] puts the words of a label in the order they are read on the screen.

use std::borrow::Cow;
use unicode_bidi::{bidi_class, BidiClass, BidiInfo, Level};

/// A letter that is written from right to left.
pub fn is_rtl(c: char) -> bool {
    matches!(bidi_class(c), BidiClass::R | BidiClass::AL)
}

pub fn has_rtl(s: &str) -> bool {
    !s.is_ascii() && s.chars().any(is_rtl)
}

/// A digit or number sign of the Arabic script: read from left to right, but the shaper, which goes
/// by the script, turns it around like a word.
pub fn is_turned_digit(c: char) -> bool {
    bidi_class(c) == BidiClass::AN || matches!(c, '\u{66a}' | '\u{6f0}'..='\u{6f9}')
}

/// Marks and joiners belong to the letter before them.
fn joins(c: char) -> bool {
    matches!(bidi_class(c), BidiClass::NSM | BidiClass::BN)
}

fn mirrored(c: char) -> char {
    match c {
        '(' => ')',
        ')' => '(',
        '[' => ']',
        ']' => '[',
        '{' => '}',
        '}' => '{',
        '<' => '>',
        '>' => '<',
        '«' => '»',
        '»' => '«',
        c => c,
    }
}

/// `text` (one line) as egui has to be given it. The line itself runs from left to right, as in the
/// rest of Glide's (English) window.
pub fn visual(text: &str) -> Cow<'_, str> {
    if !has_rtl(text) {
        return Cow::Borrowed(text);
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (word, run) in words(text) {
        // The shaper turns a word around itself.
        match word {
            Direction::Ltr | Direction::Rtl => out.extend(&chars[run]),
            Direction::Between => out.extend(chars[run].iter().rev().map(|&c| mirrored(c))),
        }
    }
    Cow::Owned(out)
}

/// For each character on the screen, from left to right: its place in `text`, and whether it is
/// part of what is written from right to left.
pub fn order(text: &str) -> Vec<(usize, bool)> {
    let mut out = Vec::new();
    for (word, run) in words(text) {
        match word {
            Direction::Ltr => out.extend(run.map(|i| (i, false))),
            _ => out.extend(run.rev().map(|i| (i, true))),
        }
    }
    out
}

/// `visual` text in parts that each run in one direction, Arabic digits on their own.
pub fn parts(visual: &str) -> impl Iterator<Item = &str> {
    let mut rest = visual;
    let plain = visual.is_ascii();
    let kind = |c| (is_rtl(c), is_turned_digit(c));
    std::iter::from_fn(move || {
        let first = kind(rest.chars().next()?);
        let end = if plain { rest.len() } else { rest.char_indices().find(|&(i, c)| i > 0 && !joins(c) && kind(c) != first).map_or(rest.len(), |(i, _)| i) };
        let (part, after) = rest.split_at(end);
        rest = after;
        Some(part)
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Direction {
    Ltr,
    /// A word from right to left.
    Rtl,
    /// Spaces and signs between such words.
    Between,
}

/// The pieces of `text` as they follow each other on the screen, as ranges of characters.
fn words(text: &str) -> Vec<(Direction, std::ops::Range<usize>)> {
    let info = BidiInfo::new(text, Some(Level::ltr()));
    let mut out = Vec::new();
    for para in &info.paragraphs {
        let (levels, runs) = info.visual_runs(para, para.range.clone());
        for run in runs {
            let first = text[..run.start].chars().count();
            let part = &text[run.clone()];
            if levels[run.start].is_ltr() {
                out.push((Direction::Ltr, first..first + part.chars().count()));
                continue;
            }
            // Last first.
            let mut pieces: Vec<(Direction, std::ops::Range<usize>)> = Vec::new();
            for (at, c) in (first..).zip(part.chars()) {
                let kind = if is_rtl(c) || (joins(c) && pieces.last().is_some_and(|p| p.0 == Direction::Rtl)) { Direction::Rtl } else { Direction::Between };
                match pieces.last_mut() {
                    Some((k, r)) if *k == kind => r.end += 1,
                    _ => pieces.push((kind, at..at + 1)),
                }
            }
            out.extend(pieces.into_iter().rev());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::visual;

    #[test]
    fn words_are_in_reading_order() {
        assert_eq!(visual("Studio Mac"), "Studio Mac");
        // Hebrew "Mac of the office": the first word ends up rightmost.
        assert_eq!(visual("מק של המשרד"), "המשרד של מק");
        assert_eq!(visual("Mac של דנה (בית)"), "Mac (בית) דנה של");
        assert_eq!(visual("ماك الاستوديو 2"), "2 الاستوديو ماك");
        assert_eq!(visual("Mac (وسائط)"), "Mac (وسائط)");
    }

    #[test]
    fn nothing_is_lost() {
        for s in ["", " ", "א", "a א b ב", "שלום, עולם!", "‏مكتب‏ 12:30"] {
            let sorted = |s: &str| {
                let mut v: Vec<char> = s.chars().map(|c| if c == ')' { '(' } else { c }).collect();
                v.sort_unstable();
                v
            };
            assert_eq!(sorted(&visual(s)), sorted(s), "{s}");
        }
    }

    #[test]
    fn parts_run_in_one_direction() {
        assert_eq!(super::parts("Studio Mac").collect::<Vec<_>>(), ["Studio Mac"]);
        let text = visual("مكتب Mac (משרד 12)").into_owned();
        assert_eq!(super::parts(&text).collect::<String>(), text);
        for p in super::parts(&text) {
            assert!(p.chars().all(super::is_rtl) || !p.chars().any(super::is_rtl), "{p}");
        }
        assert_eq!(super::parts("").count(), 0);
        assert_eq!(super::parts("Mac é ١٢:٣٠").collect::<Vec<_>>(), ["Mac é ", "١٢", ":", "٣٠"]);
    }

    #[test]
    fn every_character_has_one_place() {
        for s in ["מק", "Mac של דנה (בית) 12", "ماك"] {
            let mut o: Vec<usize> = super::order(s).into_iter().map(|p| p.0).collect();
            assert_eq!(o.len(), visual(s).chars().count());
            o.sort();
            assert!(o.into_iter().eq(0..s.chars().count()));
        }
        // The first letter is the rightmost.
        assert_eq!(super::order("מק"), [(1, true), (0, true)]);
    }
}
