//! Formatted text on the clipboard (docs/PROTOCOL.md §5.1): what of an HTML fragment or an RTF document goes
//! across, and Windows' "HTML Format". Glide never shows or loads any of it.
//!
//! The cleaning never passes markup through: it takes it apart and writes anew what it knows. The sender
//! cleans what the person copied, the receiver what the other computer sent. The reference is
//! tools/glide_clipboard.py; Swift has the same (`ClipboardFormatted.swift`).

use crate::protocol::CLIPBOARD_MAX_BYTES;
use std::borrow::Cow;
use std::collections::HashMap;

/// HTML, RTF, and a picture next to text: each, cleaned.
pub const FORMATTED_MAX: usize = 4 << 20;

const LINK_MAX: usize = 4096;

fn is_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}

fn trim(mut b: &[u8]) -> &[u8] {
    while let [f, rest @ ..] = b {
        if !is_space(*f) {
            break;
        }
        b = rest;
    }
    while let [rest @ .., l] = b {
        if !is_space(*l) {
            break;
        }
        b = rest;
    }
    b
}

fn find(h: &[u8], what: &[u8], from: usize) -> Option<usize> {
    let first = what[0];
    let mut i = from;
    while i + what.len() <= h.len() {
        i += h[i..].iter().position(|b| *b == first)?;
        if h[i..].starts_with(what) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// What a program put on the clipboard as HTML: UTF-8, or UTF-16 (it says so, or every other byte is 0).
pub fn to_utf8(b: &[u8]) -> String {
    let wide = |b: &[u8], unit: fn([u8; 2]) -> u16| {
        let s = String::from_utf16_lossy(&b.chunks_exact(2).map(|c| unit([c[0], c[1]])).collect::<Vec<_>>());
        s.strip_prefix('\u{FEFF}').map(String::from).unwrap_or(s)
    };
    match b {
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0xFE, 0xFF, ..] => wide(b, u16::from_be_bytes),
        [0xFF, 0xFE, ..] | [_, 0, _, 0, ..] => wide(b, u16::from_le_bytes),
        _ => String::from_utf8_lossy(b).into_owned(),
    }
}

/// Whether an address may stay in a link. It is opened only when somebody clicks it.
fn is_link(v: &[u8], allowed: fn(u8) -> bool) -> bool {
    let after = ["http://", "https://", "mailto:"].iter().find(|p| v.len() > p.len() && v[..p.len()].eq_ignore_ascii_case(p.as_bytes()));
    v.len() <= LINK_MAX && after.is_some_and(|p| v[p.len()..].iter().all(|b| allowed(*b)))
}

// ------------------------------------------------------------------ HTML

const DEPTH: u32 = 256;
/// Gone with what is in them.
const RAW: [&str; 17] = [
    "script", "style", "title", "textarea", "xmp", "iframe", "noembed", "noframes", "noscript", "plaintext", "template", "object", "select", "audio", "video", "canvas",
    "datalist",
];
const VOID: [&str; 4] = ["br", "hr", "wbr", "col"];
/// Their end may be missing, so they don't count as nested.
const LOOSE: [&str; 15] = ["p", "li", "dt", "dd", "tr", "td", "th", "thead", "tbody", "tfoot", "colgroup", "caption", "rb", "rt", "rp"];
const NESTED: [&str; 54] = [
    "a", "b", "strong", "i", "em", "u", "s", "strike", "del", "ins", "sub", "sup", "small", "big", "mark", "code", "kbd", "samp", "var", "pre", "tt", "q", "cite", "abbr", "dfn",
    "time", "div", "span", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "dl", "blockquote", "table", "font", "center", "address", "article", "section", "header", "footer",
    "main", "nav", "aside", "figure", "figcaption", "bdi", "bdo", "ruby",
];
/// In the order in which they are written.
const ATTRS: [&str; 20] = [
    "dir", "lang", "align", "valign", "bgcolor", "width", "height", "border", "cellpadding", "cellspacing", "colspan", "rowspan", "span", "nowrap", "start", "value", "type",
    "color", "face", "size",
];
const PROPS: [&str; 35] = [
    "color", "background", "background-color", "font", "font-family", "font-size", "font-style", "font-weight", "font-variant", "text-align", "text-decoration",
    "text-decoration-line", "text-decoration-style", "text-decoration-color", "text-indent", "text-transform", "vertical-align", "white-space", "line-height", "letter-spacing",
    "word-spacing", "direction", "width", "height", "min-width", "max-width", "list-style-type", "table-layout", "border", "border-color", "border-style", "border-width",
    "border-collapse", "border-spacing", "border-radius",
];
const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];
const MAX_KEYS: usize = 2000;
const MAX_SELECTORS: usize = 10_000;
const MAX_CLASSES: usize = 8;

/// What a tag is to the cleaning.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Void,
    Loose,
    Nested,
}

fn kind(tag: &str) -> Option<Kind> {
    if NESTED.contains(&tag) {
        Some(Kind::Nested)
    } else if LOOSE.contains(&tag) {
        Some(Kind::Loose)
    } else {
        VOID.contains(&tag).then_some(Kind::Void)
    }
}

/// Whether `tag` keeps the attribute `name`, which is one of `ATTRS`.
fn takes(tag: &str, name: &str) -> bool {
    match name {
        "dir" | "lang" | "align" => true,
        "valign" => matches!(tag, "td" | "th" | "tr" | "thead" | "tbody" | "tfoot" | "col" | "colgroup"),
        "bgcolor" => matches!(tag, "td" | "th" | "tr" | "table"),
        "width" => matches!(tag, "td" | "th" | "table" | "col" | "colgroup" | "hr"),
        "height" => matches!(tag, "td" | "th" | "tr" | "table"),
        "border" | "cellpadding" | "cellspacing" => tag == "table",
        "colspan" | "rowspan" | "nowrap" => matches!(tag, "td" | "th"),
        "span" => matches!(tag, "col" | "colgroup"),
        "start" => tag == "ol",
        "value" => tag == "li",
        "type" => matches!(tag, "ol" | "ul" | "li"),
        _ => tag == "font",
    }
}

fn is_prop(name: &str) -> bool {
    let side = |rest: &str| SIDES.contains(&rest);
    PROPS.contains(&name)
        || ["padding", "margin", "border"].iter().any(|p| {
            name.strip_prefix(p).is_some_and(|rest| match rest.strip_prefix('-') {
                None => rest.is_empty(),
                Some(rest) if side(rest) => true,
                Some(rest) => *p == "border" && rest.rsplit_once('-').is_some_and(|(s, k)| side(s) && matches!(k, "color" | "style" | "width")),
            })
        })
}

/// CSS declarations. The last of a name counts, also against a shorthand before it.
#[derive(Clone, Default)]
struct Style(Vec<(String, Vec<u8>)>);

impl Style {
    fn put(&mut self, name: &str, value: &[u8]) {
        self.0.retain(|(n, _)| n != name);
        self.0.push((name.into(), value.into()));
    }

    fn add(&mut self, more: &Style) {
        more.0.iter().for_each(|(n, v)| self.put(n, v));
    }

    fn read(css: &[u8]) -> Style {
        let mut s = Style::default();
        for d in css.split(|b| *b == b';') {
            let Some(colon) = d.iter().position(|b| *b == b':') else { continue };
            let Ok(name) = std::str::from_utf8(trim(&d[..colon])).map(str::to_ascii_lowercase) else { continue };
            if !is_prop(&name) {
                continue;
            }
            if let Some(v) = css_value(&d[colon + 1..]) {
                s.put(&name, &v);
            }
        }
        s
    }
}

/// A value that names no address and calls nothing but a color.
fn css_value(v: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(v.len().min(200));
    for word in v.split(|b| is_space(*b)).filter(|w| !w.is_empty()) {
        if !out.is_empty() {
            out.push(b' ');
        }
        out.extend(word.iter().map(|b| if *b == b'"' { b'\'' } else { *b }));
        if out.len() > 200 {
            return None;
        }
    }
    let allowed = |b: &u8| b.is_ascii_alphanumeric() || *b >= 0x80 || b" #%.,+-'/()!_".contains(b);
    if out.is_empty() || !out.iter().all(allowed) || out.iter().filter(|b| **b == b'\'').count() % 2 == 1 {
        return None;
    }
    for (i, _) in out.iter().enumerate().filter(|(_, b)| **b == b'(') {
        let start = out[..i].iter().rposition(|b| !(b.is_ascii_alphanumeric() || *b >= 0x80 || matches!(b, b'_' | b'-'))).map_or(0, |p| p + 1);
        if !["rgb", "rgba", "hsl", "hsla"].iter().any(|f| out[start..i].eq_ignore_ascii_case(f.as_bytes())) {
            return None;
        }
    }
    Some(out)
}

/// The quotation marks in an attribute's value.
fn unquote(v: &[u8]) -> Cow<'_, [u8]> {
    if !v.contains(&b'&') {
        return Cow::Borrowed(v);
    }
    let (mut out, mut i) = (Vec::with_capacity(v.len()), 0);
    while i < v.len() {
        let quote = [("&quot;", b'"'), ("&#34;", b'"'), ("&#39;", b'\''), ("&apos;", b'\'')].iter().find(|(q, _)| v[i..].starts_with(q.as_bytes()));
        out.push(quote.map_or(v[i], |q| q.1));
        i += quote.map_or(1, |q| q.0.len());
    }
    Cow::Owned(out)
}

fn is_name(b: &[u8]) -> bool {
    !b.is_empty() && b.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The simple rules (`td`, `.name`, `td.name`) of the `<style>`s: Excel's tables need them.
struct Sheet {
    rules: HashMap<(String, Vec<u8>), Style>,
    /// How many more selectors are looked at.
    budget: usize,
}

impl Sheet {
    fn read(&mut self, css: &[u8]) {
        let mut plain = Vec::with_capacity(css.len());
        let mut i = 0;
        // The marks of a comment in HTML first: together they can't make one in CSS.
        while i < css.len() {
            let mark = [&b"<!--"[..], b"-->"].iter().find(|m| css[i..].starts_with(m)).map_or(0, |m| m.len());
            plain.push(if mark > 0 { b' ' } else { css[i] });
            i += mark.max(1);
        }
        let mut css = Vec::with_capacity(plain.len());
        i = 0;
        while i < plain.len() {
            if plain[i..].starts_with(b"/*") {
                css.push(b' ');
                i = find(&plain, b"*/", i + 2).map_or(plain.len(), |e| e + 2);
            } else {
                css.push(plain[i]);
                i += 1;
            }
        }
        i = 0;
        while let Some(open) = find(&css, b"{", i) {
            let names = &css[i..open];
            let names = trim(&names[names.iter().rposition(|b| *b == b';').map_or(0, |p| p + 1)..]);
            i = open + 1;
            if names.starts_with(b"@") {
                let mut depth = 1;
                while depth > 0 && i < css.len() {
                    depth += match css[i] {
                        b'{' => 1,
                        b'}' => -1,
                        _ => 0,
                    };
                    i += 1;
                }
                continue;
            }
            let Some(close) = find(&css, b"}", open) else { return };
            i = close + 1;
            let style = Style::read(&css[open + 1..close]);
            if style.0.is_empty() {
                continue;
            }
            for s in names.split(|b| *b == b',') {
                if self.budget == 0 {
                    return;
                }
                self.budget -= 1;
                let s = trim(s);
                let dot = s.iter().position(|b| *b == b'.');
                let (tag, class) = (&s[..dot.unwrap_or(s.len())], dot.map(|d| &s[d + 1..]));
                let tag_ok = tag.is_empty() || tag[0].is_ascii_alphabetic() && tag.iter().all(u8::is_ascii_alphanumeric);
                if s.is_empty() || !tag_ok || class.is_some_and(|c| !is_name(c)) {
                    continue;
                }
                let key = (String::from_utf8_lossy(tag).to_ascii_lowercase(), class.unwrap_or_default().to_vec());
                if self.rules.len() < MAX_KEYS || self.rules.contains_key(&key) {
                    self.rules.entry(key).or_default().add(&style);
                }
            }
        }
    }

    fn of(&self, tag: &str, class: &[u8]) -> Option<&Style> {
        self.rules.get(&(tag.to_string(), class.to_vec()))
    }
}

/// From after a tag's name: its attributes, and the position after `>`. None: it never ends.
type Attributes<'a> = Vec<(String, &'a [u8])>;

fn attributes(h: &[u8], mut i: usize) -> Option<(Attributes<'_>, usize)> {
    let mut out: Attributes = Vec::new();
    loop {
        while is_space(*h.get(i)?) || h[i] == b'/' {
            i += 1;
        }
        if h[i] == b'>' {
            return Some((out, i + 1));
        }
        let start = i;
        i += 1;
        while h.get(i).is_some_and(|b| !is_space(*b) && !matches!(b, b'/' | b'>' | b'=')) {
            i += 1;
        }
        let name = &h[start..i];
        let mut value = &[][..];
        while h.get(i).is_some_and(|b| is_space(*b)) {
            i += 1;
        }
        if h.get(i) == Some(&b'=') {
            i += 1;
            while h.get(i).is_some_and(|b| is_space(*b)) {
                i += 1;
            }
            if let Some(quote @ (b'"' | b'\'')) = h.get(i) {
                let end = find(h, &[*quote], i + 1)?;
                value = &h[i + 1..end];
                i = end + 1;
            } else {
                let start = i;
                while h.get(i).is_some_and(|b| !is_space(*b) && *b != b'>') {
                    i += 1;
                }
                value = &h[start..i];
            }
        }
        // The first of a name counts. Only those that are looked at are kept, so that there are few.
        let known = |n: &str| name.eq_ignore_ascii_case(n.as_bytes());
        if (ATTRS.iter().any(|a| known(a)) || ["href", "class", "style"].iter().any(|a| known(a))) && !out.iter().any(|(n, _)| known(n)) {
            out.push((String::from_utf8_lossy(name).to_ascii_lowercase(), value));
        }
    }
}

fn digits(v: &[u8], max: usize) -> bool {
    (1..=max).contains(&v.len()) && v.iter().all(u8::is_ascii_digit)
}

/// What is written for an attribute.
fn attribute(name: &str, v: &[u8]) -> Option<Vec<u8>> {
    let v = trim(v);
    let one_of = |all: &[&str]| all.iter().find(|a| v.eq_ignore_ascii_case(a.as_bytes())).map(|a| a.as_bytes().to_vec());
    let ok = match name {
        "nowrap" => return Some(b"nowrap".to_vec()),
        "dir" => return one_of(&["ltr", "rtl", "auto"]),
        "align" => return one_of(&["left", "right", "center", "justify"]),
        "valign" => return one_of(&["top", "middle", "bottom", "baseline"]),
        "face" => return css_value(&unquote(v)).filter(|v| !v.contains(&b'(')),
        "lang" => v.len() <= 35 && !v.is_empty() && v.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-'),
        "bgcolor" | "color" => match v {
            [b'#', hex @ ..] => (3..=8).contains(&hex.len()) && hex.iter().all(u8::is_ascii_hexdigit),
            _ => (1..=20).contains(&v.len()) && v.iter().all(u8::is_ascii_alphabetic),
        },
        "width" | "height" => digits(v.strip_suffix(b"%").unwrap_or(v), 5),
        "border" | "cellpadding" | "cellspacing" => digits(v, 3),
        "colspan" | "rowspan" | "span" => digits(v, 4) && v[0] != b'0',
        "start" | "value" => digits(v.strip_prefix(b"-").unwrap_or(v), 6),
        "type" => matches!(v, b"1" | b"a" | b"A" | b"i" | b"I") || one_of(&["disc", "circle", "square"]).is_some(),
        "size" => matches!(v, [b'0'..=b'9'] | [b'+' | b'-', b'0'..=b'9']),
        _ => false,
    };
    ok.then(|| v.to_vec())
}

/// HTML -> the fragment that goes across. None: nothing formatted is left, or it is too large.
pub fn clean_html(html: &str) -> Option<String> {
    if html.len() > CLIPBOARD_MAX_BYTES {
        return None;
    }
    let raw = html.as_bytes();
    let mut h = Vec::with_capacity(raw.len());
    for (i, b) in raw.iter().enumerate() {
        match b {
            b'\r' if raw.get(i + 1) == Some(&b'\n') => {}
            b'\r' => h.push(b'\n'),
            0..=8 | 11..=31 | 0x7F => {}
            _ => h.push(*b),
        }
    }
    let h = &h[..];
    let n = h.len();
    // Windows marks what was copied. The rest is there for its styles and the tags around it.
    let first = find(h, b"<!--StartFragment-->", 0).unwrap_or(0);
    let last = find(h, b"<!--EndFragment-->", first).unwrap_or(n);
    let mut out: Vec<u8> = Vec::with_capacity(n.min(FORMATTED_MAX));
    let mut open: HashMap<String, u32> = HashMap::new();
    let (mut depth, mut tags) = (0, false);
    let mut sheet = Sheet { rules: HashMap::new(), budget: MAX_SELECTORS };
    let mut i = 0;
    while i < n {
        if out.len() > FORMATTED_MAX {
            return None;
        }
        let lt = h[i..].iter().position(|b| *b == b'<').map_or(n, |p| i + p);
        if lt > i {
            let (a, b) = (i.max(first), lt.min(last));
            for c in h.get(a..b).unwrap_or_default() {
                match c {
                    b'>' => out.extend(b"&gt;"),
                    _ => out.push(*c),
                }
            }
            i = lt;
            continue;
        }
        let next = h.get(i + 1).copied().unwrap_or(0);
        let past = |from| find(h, b">", from).map_or(n, |e| e + 1);
        if h[i..].starts_with(b"<!--") {
            i = find(h, b"-->", i + 4).map_or(n, |e| e + 3);
            continue;
        }
        let end = next == b'/';
        if matches!(next, b'!' | b'?') || end && !h.get(i + 2).is_some_and(u8::is_ascii_alphabetic) {
            i = past(i);
            continue;
        }
        if !end && !next.is_ascii_alphabetic() {
            if (first..last).contains(&i) {
                out.extend(b"&lt;");
            }
            i += 1;
            continue;
        }
        let start = i + 1 + usize::from(end);
        let stop = h[start..].iter().position(|b| is_space(*b) || matches!(b, b'/' | b'>')).map_or(n, |p| start + p);
        let tag = String::from_utf8_lossy(&h[start..stop]).to_ascii_lowercase();
        if end {
            i = past(stop);
            if let Some(count) = open.get_mut(&tag).filter(|c| **c > 0) {
                *count -= 1;
                depth -= u32::from(kind(&tag) == Some(Kind::Nested));
                out.extend(format!("</{tag}>").as_bytes());
            }
            continue;
        }
        let Some((attrs, after)) = attributes(h, stop) else { break };
        i = after;
        if RAW.contains(&&tag[..]) {
            let close = format!("</{tag}");
            let end = (i..n).find(|p| h[*p] == b'<' && h.get(*p..*p + close.len()).is_some_and(|c| c.eq_ignore_ascii_case(close.as_bytes()))).unwrap_or(n);
            if tag == "style" {
                sheet.read(&h[i..end]);
            }
            i = end;
            continue;
        }
        let Some(kind) = kind(&tag).filter(|k| *k != Kind::Nested || depth < DEPTH) else { continue };
        let of = |name: &str| attrs.iter().find(|(n, _)| n == name).map(|(_, v)| *v);
        let link = of("href").map(trim).filter(|v| is_link(v, |b| b > 0x20 && b != 0x7F && !b"\"<>`".contains(&b)));
        if tag == "a" && link.is_none() {
            continue;
        }
        let mut all = Vec::new();
        if !matches!(&tag[..], "br" | "wbr") {
            all.extend(ATTRS.iter().filter(|a| takes(&tag, a)).filter_map(|a| Some((*a, attribute(a, of(a)?)?))));
            all.extend(link.filter(|_| tag == "a").map(|v| ("href", v.to_vec())));
            let mut style = sheet.of(&tag, b"").cloned().unwrap_or_default();
            if !sheet.rules.is_empty() {
                for class in of("class").unwrap_or_default().split(|b| is_space(*b)).filter(|c| is_name(c)).take(MAX_CLASSES) {
                    [sheet.of("", class), sheet.of(&tag, class)].into_iter().flatten().for_each(|s| style.add(s));
                }
            }
            style.add(&Style::read(&unquote(of("style").unwrap_or_default())));
            if !style.0.is_empty() {
                let text: Vec<Vec<u8>> = style.0.iter().map(|(n, v)| [n.as_bytes(), b":", v].concat()).collect();
                all.push(("style", text.join(&b';')));
            }
        }
        out.extend(format!("<{tag}").as_bytes());
        for (name, v) in all {
            out.extend(format!(" {name}=\"").as_bytes());
            out.extend(v);
            out.push(b'"');
        }
        out.push(b'>');
        tags = true;
        if kind != Kind::Void {
            *open.entry(tag).or_default() += 1;
            depth += u32::from(kind == Kind::Nested);
        }
    }
    (tags && out.len() <= FORMATTED_MAX).then(|| String::from_utf8(out).ok()).flatten()
}

/// A cleaned fragment as a document of its own, for programs that take UTF-8 for something else unless it is
/// said (macOS, Linux).
pub fn html_document(fragment: &str) -> String {
    format!("<html><head><meta charset=\"utf-8\"></head><body>{fragment}</body></html>")
}

/// Windows' "HTML Format": the document in it, with the marks around what was copied. Its header, which can
/// name the page that was copied from, is left out.
pub fn from_windows(b: &[u8]) -> Option<String> {
    let end = b.iter().position(|b| *b == b'<').unwrap_or(b.len());
    let at = |name: &str| {
        let line = b[..end].split(|b| matches!(b, b'\r' | b'\n')).find_map(|l| l.strip_prefix(name.as_bytes())?.strip_prefix(b":"))?;
        std::str::from_utf8(trim(line)).ok()?.parse::<usize>().ok()
    };
    let part = |from: &str, to: &str| b.get(at(from)?..at(to)?).filter(|p| !p.is_empty());
    part("StartHTML", "EndHTML").or_else(|| part("StartFragment", "EndFragment")).map(|p| String::from_utf8_lossy(p.split(|b| *b == 0).next().unwrap_or_default()).into_owned())
}

/// A cleaned fragment as Windows' "HTML Format", with the NUL that Windows' own programs expect.
pub fn to_windows(fragment: &str) -> Vec<u8> {
    const BEFORE: &str = "<html><body>\r\n<!--StartFragment-->";
    const AFTER: &str = "<!--EndFragment-->\r\n</body></html>";
    let header = |a: usize, b: usize, c: usize, d: usize| format!("Version:0.9\r\nStartHTML:{a:010}\r\nEndHTML:{b:010}\r\nStartFragment:{c:010}\r\nEndFragment:{d:010}\r\n");
    let html = header(0, 0, 0, 0).len();
    let start = html + BEFORE.len();
    let end = start + fragment.len();
    [&header(html, end + AFTER.len(), start, end), BEFORE, fragment, AFTER, "\0"].concat().into_bytes()
}

// ------------------------------------------------------------------ RTF

const RTF_DEPTH: usize = 100;
const MAX_FONTS: u32 = 4096;
const INSTRUCTION_MAX: usize = 8192;
/// Gone with the rest of their group, as everything that `\*` marks as optional.
const SKIPPED: [&str; 69] = [
    "info", "pict", "object", "stylesheet", "header", "headerl", "headerr", "headerf", "footer", "footerl", "footerr", "footerf", "footnote", "annotation", "ftnsep",
    "ftnsepc", "ftncn", "aftnsep", "aftnsepc", "aftncn", "title", "subject", "author", "operator", "manager", "company", "category", "keywords", "comment", "doccomm",
    "hlinkbase", "creatim", "revtim", "printim", "buptim", "nonshppict", "shp", "shpinst", "shprslt", "shptxt", "sp", "sn", "sv", "do", "tc", "tcn", "xe", "rxe", "txe",
    "bkmkstart", "bkmkend", "private", "template", "filetbl", "revtbl", "listtable", "listoverridetable", "rsidtbl", "generator", "xmlnstbl", "themedata",
    "colorschememapping", "datastore", "latentstyles", "objdata", "objclass", "objname", "nonesttables", "fldtype",
];
const WORDS: [&str; 183] = [
    "fonttbl", "colortbl", "ansi", "mac", "pc", "pca", "ansicpg", "deff", "deflang", "deflangfe", "uc", "u", "f", "fnil", "froman", "fswiss", "fmodern", "fscript",
    "fdecor", "ftech", "fbidi", "fcharset", "fprq", "cpg", "red", "green", "blue", "plain", "b", "i", "ul", "ulnone", "ulw", "uld", "uldb", "uldash", "uldashd",
    "uldashdd", "ulth", "ulwave", "ulc", "strike", "striked", "sub", "super", "nosupersub", "up", "dn", "fs", "cf", "cb", "highlight", "chcbpat", "caps", "scaps",
    "expnd", "expndtw", "kerning", "lang", "langfe", "ltrch", "rtlch", "pard", "par", "line", "tab", "tx", "tqc", "tqr", "tqdec", "ql", "qc", "qr", "qj", "li", "ri",
    "fi", "lin", "rin", "sa", "sb", "sl", "slmult", "keep", "keepn", "widctlpar", "nowidctlpar", "contextualspacing", "ltrpar", "rtlpar", "page", "cbpat", "brdrt",
    "brdrb", "brdrl", "brdrr", "brdrs", "brdrth", "brdrsh", "brdrdb", "brdrdot", "brdrdash", "brdrhair", "brdrnone", "brdrnil", "brdrw", "brdrcf", "brsp", "trowd", "row",
    "nestrow", "cell", "nestcell", "cellx", "intbl", "itap", "lastrow", "irow", "irowband", "trgaph", "trleft", "trql", "trqc", "trqr", "trrh", "trhdr", "trkeep",
    "trftsWidth", "trwWidth", "trautofit", "trpaddl", "trpaddr", "trpaddt", "trpaddb", "trpaddfl", "trpaddfr", "trpaddft", "trpaddfb", "trbrdrt", "trbrdrl", "trbrdrb",
    "trbrdrr", "trbrdrh", "trbrdrv", "clvertalt", "clvertalc", "clvertalb", "clbrdrt", "clbrdrl", "clbrdrb", "clbrdrr", "clcbpat", "clwWidth", "clftsWidth", "clNoWrap",
    "clmgf", "clmrg", "clvmgf", "clvmrg", "clpadl", "clpadr", "clpadt", "clpadb", "clpadfl", "clpadfr", "clpadft", "clpadfb", "emdash", "endash", "emspace", "enspace",
    "qmspace", "bullet", "lquote", "rquote", "ldblquote", "rdblquote", "zwj", "zwnj", "zwbo", "zwnbo", "ltrmark", "rtlmark",
];

/// How a word's number is limited; a word that needs one is gone without it.
fn rtf_limits(word: &str) -> Option<std::ops::RangeInclusive<i64>> {
    match word {
        "f" | "deff" => Some(0..=32767),
        "u" => Some(-32768..=65535),
        "uc" => Some(0..=100),
        _ => None,
    }
}

/// A control word after its backslash.
struct Word<'a> {
    name: &'a str,
    /// There is a number, which `number` has unless it has too many digits.
    numbered: bool,
    number: Option<i64>,
    /// The position after it.
    end: usize,
}

fn word(r: &[u8], at: usize) -> Option<Word<'_>> {
    let count = |from: usize, is: fn(&u8) -> bool| r.get(from..).unwrap_or_default().iter().take_while(|b| is(b)).count();
    let letters = at + count(at, u8::is_ascii_alphabetic);
    if letters == at {
        return None;
    }
    let sign = usize::from(r.get(letters) == Some(&b'-'));
    let digits = count(letters + sign, u8::is_ascii_digit);
    let numbered = digits > 0;
    let mut end = if numbered { letters + sign + digits } else { letters };
    let number = std::str::from_utf8(&r[letters..end]).ok().filter(|_| numbered && digits <= 10).and_then(|n| n.parse().ok());
    end += usize::from(r.get(end) == Some(&b' '));
    Some(Word { name: std::str::from_utf8(&r[at..letters]).ok()?, numbered, number, end })
}

/// The address in a field's instruction, from its group's inside. None too if it has binary data: that may hold
/// braces, so this would see another end of the group than `clean_rtf`, and read the rest again and again.
fn hyperlink(r: &[u8], mut i: usize) -> Option<Vec<u8>> {
    let (mut text, mut depth) = (Vec::new(), 1);
    while let Some(c) = r.get(i) {
        match c {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            b'\\' => {
                if let Some(w) = word(r, i + 1) {
                    if w.name == "bin" {
                        return None;
                    }
                    i = w.end;
                    continue;
                }
                i += 1;
                match r.get(i) {
                    Some(b @ (b'\\' | b'{' | b'}')) => text.push(*b),
                    Some(b'\'') => text.push(0), // no part of an address that is let through
                    _ => {}
                }
            }
            b'\r' | b'\n' => {}
            _ => text.push(*c),
        }
        if text.len() > INSTRUCTION_MAX {
            return None;
        }
        i += 1;
    }
    let spaces = |b: &[u8]| b.iter().take_while(|b| **b == b' ').count();
    let t = &text[spaces(&text)..];
    let t = t.get(9..).filter(|_| t[..9].eq_ignore_ascii_case(b"HYPERLINK"))?;
    let t = t[spaces(t)..].strip_prefix(b"\"").filter(|_| spaces(t) > 0)?;
    let url = &t[..t.iter().position(|b| *b == b'"')?];
    is_link(url, |b| matches!(b, 0x21..=0x7E) && !b"\"<>`\\{}".contains(&b)).then(|| url.to_vec())
}

#[derive(Clone, Copy)]
struct Group {
    skip: bool,
    /// Its brace was written, at `at`.
    open: bool,
    at: usize,
    fonts: bool,
    /// A link was written in it.
    link: bool,
}

/// What is written.
struct Rtf(Vec<u8>);

impl Rtf {
    /// The rest of the group is left out. True = nothing of it was written.
    fn skip(&mut self, g: &mut Group) -> bool {
        g.skip = true;
        let empty = g.open && self.0.len() == g.at + 1;
        if empty {
            self.0.pop();
            g.open = false;
        }
        empty
    }

    fn close(&mut self, g: Group) {
        if g.open && self.0.len() == g.at + 1 {
            self.0.pop(); // empty
        } else if g.open {
            self.0.push(b'}');
        }
    }

    fn add(&mut self, b: &[u8]) {
        self.0.extend_from_slice(b);
    }
}

/// RTF -> the document that goes across (ASCII). None: not RTF, too deep or too large.
pub fn clean_rtf(r: &[u8]) -> Option<String> {
    if r.len() > CLIPBOARD_MAX_BYTES || !r.starts_with(b"{\\") {
        return None;
    }
    let head = word(r, 2).filter(|w| w.name == "rtf")?;
    let mut out = Rtf(Vec::with_capacity(r.len().min(FORMATTED_MAX)));
    out.add(b"{\\rtf1 ");
    // Fonts come each in a group of its own, or one after the other in one group.
    let (mut i, mut fonts, mut names) = (head.end, 0, 0);
    let mut groups = vec![Group { skip: false, open: true, at: 0, fonts: false, link: false }];
    while i < r.len() {
        if out.0.len() > FORMATTED_MAX {
            return None;
        }
        let depth = groups.len();
        let Some(g) = groups.last_mut() else { break };
        let c = r[i];
        i += 1;
        match c {
            b'{' => {
                fonts += u32::from(g.fonts);
                if depth >= RTF_DEPTH || fonts > MAX_FONTS {
                    return None;
                }
                let inner = Group { open: !g.skip, at: out.0.len(), link: false, ..*g };
                if inner.open {
                    out.0.push(c);
                }
                groups.push(inner);
            }
            b'}' => {
                let g = *g;
                groups.pop();
                out.close(g);
            }
            b'\\' => {
                let mut star = false;
                if r.get(i) == Some(&b'*') {
                    star = true;
                    i += 1;
                    while r.get(i).is_some_and(|b| matches!(b, b' ' | b'\r' | b'\n')) {
                        i += 1;
                    }
                    if r.get(i) != Some(&b'\\') {
                        out.skip(g);
                        continue;
                    }
                    i += 1;
                }
                if let Some(w) = word(r, i) {
                    i = w.end;
                    if w.name == "bin" {
                        i = i.saturating_add(w.number.unwrap_or(0).max(0) as usize);
                    }
                    if g.skip {
                        continue;
                    }
                    if w.name == "fldinst" {
                        let link = hyperlink(r, i);
                        let untouched = out.skip(g);
                        let up = depth.checked_sub(2).map(|d| &mut groups[d]).filter(|up| untouched && up.open && !up.link);
                        if let (Some(up), Some(link)) = (up, link) {
                            up.link = true;
                            out.add(b"\\field {\\*\\fldinst {HYPERLINK \"");
                            out.add(&link);
                            out.add(b"\"}}");
                        }
                    } else if star && w.name != "nesttableprops" || SKIPPED.contains(&w.name) {
                        out.skip(g);
                    } else if star {
                        out.add(b"\\*\\nesttableprops ");
                    } else if w.name == "fldrslt" {
                        if depth > 1 && groups[depth - 2].link {
                            out.add(b"\\fldrslt ");
                        }
                    } else if WORDS.contains(&w.name) {
                        let fits = w.number.is_some_and(|n| rtf_limits(w.name).map_or(n.abs() < 1 << 31, |l| l.contains(&n)));
                        if if w.numbered { fits } else { rtf_limits(w.name).is_none() } {
                            g.fonts |= w.name == "fonttbl";
                            names += u32::from(g.fonts && w.name == "f");
                            if names > MAX_FONTS {
                                return None;
                            }
                            out.add(b"\\");
                            out.add(w.name.as_bytes());
                            w.number.into_iter().for_each(|n| out.add(n.to_string().as_bytes()));
                            out.add(b" ");
                        }
                    }
                    continue;
                }
                let symbol = r.get(i).copied().unwrap_or(0);
                i += 1;
                if star {
                    out.skip(g);
                }
                if g.skip {
                    continue;
                }
                match symbol {
                    b'\'' => {
                        if let Some(hex) = r.get(i..i + 2).filter(|h| h.iter().all(u8::is_ascii_hexdigit)) {
                            out.add(b"\\'");
                            out.add(&hex.to_ascii_lowercase());
                            i += 2;
                        }
                    }
                    b'~' | b'-' | b'_' | b'\\' | b'{' | b'}' => out.add(&[b'\\', symbol]),
                    b'\r' | b'\n' => out.add(b"\\par "),
                    b'\t' => out.add(b"\\tab "),
                    _ => {}
                }
            }
            _ if g.skip => {}
            b'\t' => out.add(b"\\tab "),
            0x20..=0x7E => out.0.push(c),
            0x80.. => out.add(format!("\\'{c:02x}").as_bytes()),
            _ => {}
        }
    }
    while let Some(g) = groups.pop() {
        out.close(g);
    }
    (out.0.len() <= FORMATTED_MAX).then(|| String::from_utf8(out.0).ok()).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../docs/clipboard-vectors.json")).unwrap()
    }

    #[test]
    fn cleans_like_the_reference() {
        let v = vectors();
        let latin1 = |s: &str| s.chars().map(|c| c as u8).collect::<Vec<u8>>();
        for kind in ["html", "rtf"] {
            let cases = v[kind].as_array().unwrap();
            assert!(cases.len() > 300);
            for c in cases {
                let s = c["in"].as_str().unwrap();
                let got = if kind == "html" { clean_html(s) } else { clean_rtf(&latin1(s)) };
                assert_eq!(got.as_deref(), c["out"].as_str(), "{kind}: {s:?}");
                // What comes out once isn't changed by the other computer.
                if let Some(got) = got {
                    assert_eq!(if kind == "html" { clean_html(&got) } else { clean_rtf(got.as_bytes()) }, Some(got));
                }
            }
        }
        for c in v["utf8"].as_array().unwrap() {
            let b = crate::util::unhex(c["in"].as_str().unwrap());
            assert_eq!(to_utf8(&b), c["out"].as_str().unwrap());
        }
    }

    #[test]
    fn too_much_is_left_out_as_a_whole() {
        let a = "a".repeat(FORMATTED_MAX);
        assert!(clean_html(&format!("<b>{a}")).is_none() && clean_rtf(format!("{{\\rtf1 {a}").as_bytes()).is_none());
        // Small input, large output: a style for every cell.
        let sheet = format!("<style>td{{font-family:{}}}</style>{}", "x".repeat(200), "<td>".repeat(100_000));
        assert!(clean_html(&sheet).is_none());
        // Many rules and many tags stay quick.
        let start = std::time::Instant::now();
        clean_html(&format!("<style>{}</style>", "p,p,p,p,p,p,p,p{color:red;margin:0;padding:0}".repeat(100_000)));
        clean_html(&"<b x='".repeat(500_000));
        clean_html(&"<script>".repeat(500_000));
        clean_rtf(format!("{{\\rtf1{}", "{\\field{\\*\\fldinst x}}".repeat(100_000)).as_bytes());
        clean_rtf(format!("{{\\rtf1{}", "{\\fldinst\\bin1 {}".repeat(500_000)).as_bytes());
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }

    #[test]
    fn many_fonts_are_refused() {
        for font in ["{\\f0 a;}", "\\f0 a;"] {
            let table = |n: usize| format!("{{\\rtf1{{\\fonttbl{}}}a}}", font.repeat(n));
            assert!(clean_rtf(table(4096).as_bytes()).is_some() && clean_rtf(table(4097).as_bytes()).is_none(), "{font}");
        }
        assert!(clean_rtf(format!("{{\\rtf1{}}}", "\\f0 a".repeat(5000)).as_bytes()).is_some(), "used, not declared");
    }

    #[test]
    fn windows_html_format() {
        let made = to_windows("<b>é</b>");
        let text = String::from_utf8(made.clone()).unwrap();
        let at = |name: &str| text.lines().find_map(|l| l.strip_prefix(name)).unwrap().parse::<usize>().unwrap();
        assert_eq!(&made[at("StartFragment:")..at("EndFragment:")], "<b>é</b>".as_bytes());
        assert!(made[at("StartHTML:")..at("EndHTML:")].starts_with(b"<html>") && made[..at("EndHTML:")].ends_with(b"</html>"));
        assert_eq!(clean_html(&from_windows(&made).unwrap()).unwrap().trim(), "<b>é</b>");
        // The address of the page isn't in it.
        let page = "Version:1.0\r\nStartHTML:000000125\r\nEndHTML:000000199\r\nStartFragment:000000157\r\nEndFragment:000000165\r\nSourceURL:https://example.com/a\r\n";
        let whole = format!("{page}<html><body>\r\n<!--StartFragment--><i>x</i><!--EndFragment-->\r\n</body></html>").replace("125", &format!("{:03}", page.len()));
        let whole = whole.replace("199", &format!("{:03}", whole.len()));
        let got = from_windows(whole.as_bytes()).unwrap();
        assert!(!got.contains("example.com") && clean_html(&got).unwrap().trim() == "<i>x</i>");
        // Without a document: only the fragment.
        assert_eq!(from_windows(b"StartHTML:-1\nEndHTML:-1\nStartFragment:79\nEndFragment:87\nSourceURL:file:///C:/x\n<i>a</i>b"), Some("<i>a</i>".into()));
        for bad in ["", "StartHTML:5\nEndHTML:2\n<b>", "StartHTML:0\nEndHTML:99999\n<b>", "StartFragment:99999999999999999999999\nEndFragment:3\n<", "<b>StartHTML:0\nEndHTML:3"] {
            assert_eq!(from_windows(bad.as_bytes()), None, "{bad}");
        }
    }
}
