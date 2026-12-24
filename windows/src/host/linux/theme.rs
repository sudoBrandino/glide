//! Finds out which cursor of the installed themes is on the screen.
//!
//! Hyprland (0.57.2) says that the cursor has changed, but shares only a blank picture of it. The
//! themes' files are readable though, and a small capture around the pointer shows the cursor in use:
//! this compares the two. What a cursor covers completely doesn't depend on the background, so one
//! capture is enough, also over a video and while the mouse moves. It answers only when it is sure.

use crate::host::video::CursorImage;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{Hash, Hasher};
use std::io::Read;
use std::os::unix::fs::{FileExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

/// Rounding in the desktop's drawing, per color channel.
const TOLERANCE: i32 = 3;
/// How many clearly dark and how many clearly bright pixels a match needs, so that an even
/// background is never taken for a cursor.
const CONTRAST: usize = 6;
/// Limits for files anybody can put into a theme.
const MAX_SIDE: u32 = 512;
const MAX_SHAPES: usize = 4096;
const MAX_INDEX: u64 = 64 << 10;
/// Pixels read and drawn for one picture size. Adwaita and both Breeze themes together need three
/// quarters of it at 96x96. A look at a file's list entry counts as a few.
const MAX_PIXELS: usize = 8 << 20;
const ENTRY: usize = 16;
/// Pixels compared in one search, so that a theme made of nearly invisible pictures, which fit almost
/// anywhere, can't keep the computer busy. The largest cursors of Adwaita and Breeze on a white window
/// need a third of it for each way they may have been made.
const MAX_COMPARED: usize = 384 << 20;

/// A small capture, as B, G, R.
#[derive(Clone, PartialEq)]
pub struct Shot {
    pub w: i32,
    pub h: i32,
    pub bgr: Vec<[u8; 3]>,
}

/// Where to look in a `Shot`, both ends included.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Area {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// The size of a cursor's picture, and how much larger or smaller the desktop draws it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Made {
    pub size: (u32, u32),
    pub drawn: f64,
}

/// One pixel of a cursor and the colors the screen can show there, whatever is behind it.
struct Test {
    x: i32,
    y: i32,
    low: [u8; 3],
    high: [u8; 3],
    /// Brightness, for pixels that are (nearly) opaque.
    light: Option<u8>,
}

struct Shape {
    file: usize,
    w: u32,
    h: u32,
    hot: (i32, i32),
    /// As drawn, premultiplied B, G, R, A.
    px: Vec<u8>,
    tests: Vec<Test>,
}

/// The cursors that have one picture size, as drawn on the display.
struct Set {
    shapes: Vec<Shape>,
    seen: HashSet<u64>,
    files: HashSet<PathBuf>,
    /// Not only the theme in use, but all that are installed.
    all: bool,
    /// What is left of `MAX_PIXELS`.
    room: usize,
}

pub struct Themes {
    dirs: Vec<PathBuf>,
    name: String,
    sets: HashMap<((u32, u32), u64), Set>,
}

impl Themes {
    pub fn installed() -> Themes {
        let dirs = match std::env::var("XCURSOR_PATH") {
            Ok(p) if !p.is_empty() => std::env::split_paths(&p).collect(),
            _ => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| Some(home.as_ref()?.join(".local/share")));
                let own = [data.map(|d| d.join("icons")), home.map(|h| h.join(".icons"))];
                own.into_iter().flatten().chain(["/usr/share/icons", "/usr/share/pixmaps"].map(PathBuf::from)).collect()
            }
        };
        Themes::new(dirs, std::env::var("XCURSOR_THEME").ok().filter(|t| !t.is_empty()).unwrap_or_else(|| "default".into()))
    }

    fn new(dirs: Vec<PathBuf>, name: String) -> Themes {
        Themes { dirs, name, sets: HashMap::new() }
    }

    /// The cursor in `shot` whose hotspot is in `at`, as one of `made`. None = not sure.
    pub fn find(&mut self, made: &[Made], shot: &Shot, at: Area) -> Option<CursorImage> {
        self.find_within(made, shot, at, &mut MAX_COMPARED.clone())
    }

    /// `left`: how many pixels may still be compared.
    fn find_within(&mut self, made: &[Made], shot: &Shot, at: Area, left: &mut usize) -> Option<CursorImage> {
        made.iter().find_map(|m| self.set(m).find(shot, at, left))
    }

    /// The same, but in all installed themes: one that was set while the desktop runs isn't in our
    /// environment. Takes much longer.
    pub fn search(&mut self, made: &[Made], shot: &Shot, at: Area) -> Option<CursorImage> {
        let mut left = MAX_COMPARED;
        if let Some(i) = self.find_within(made, shot, at, &mut left) {
            return Some(i);
        }
        let others: Vec<_> = self.dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|t| t.path().join("cursors")).collect();
        let new: Vec<Made> = made.iter().filter(|m| !std::mem::replace(&mut self.set(m).all, true)).copied().collect();
        for m in &new {
            self.set(m).load(&others, m);
        }
        self.find_within(&new, shot, at, &mut left)
    }

    /// The cursors of the theme in use, read from its files the first time.
    fn set(&mut self, made: &Made) -> &mut Set {
        let (dirs, name) = (&self.dirs, &self.name);
        self.sets.entry((made.size, made.drawn.to_bits())).or_insert_with(|| {
            let mut set = Set { shapes: Vec::new(), seen: HashSet::new(), files: HashSet::new(), all: false, room: MAX_PIXELS };
            set.load(&chain(dirs, name), made);
            set
        })
    }
}

/// The cursor folders of a theme and the themes it inherits from.
fn chain(dirs: &[PathBuf], name: &str) -> Vec<PathBuf> {
    let (mut out, mut names, mut next) = (Vec::new(), Vec::new(), vec![name.to_string()]);
    while let Some(n) = next.pop() {
        if names.contains(&n) || n.contains('/') || names.len() > 32 {
            continue;
        }
        for dir in dirs.iter().map(|d| d.join(&n)) {
            out.push(dir.join("cursors"));
            let mut index = Vec::new();
            let _ = open(&dir.join("index.theme")).map(|f| f.take(MAX_INDEX).read_to_end(&mut index));
            let index = String::from_utf8_lossy(&index);
            let inherits = index.lines().filter_map(|l| l.trim().strip_prefix("Inherits")?.trim_start().strip_prefix('='));
            next.extend(inherits.flat_map(|l| l.split([',', ';', ' '])).filter(|s| !s.is_empty()).map(str::to_string));
        }
        names.push(n);
    }
    out
}

impl Set {
    /// Adds the cursors in `dirs`: all or, beyond the limits, none. With some missing, a similar one
    /// could be taken for the one in use.
    fn load(&mut self, dirs: &[PathBuf], made: &Made) {
        let before = self.shapes.len();
        for f in dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten() {
            // Most names are links to a few files.
            let Ok(path) = f.path().canonicalize() else { continue };
            if self.files.contains(&path) {
                continue;
            }
            let Some(f) = open(&path) else { continue };
            self.files.insert(path);
            if !self.add(&f, made) || self.shapes.len() > MAX_SHAPES || self.files.len() > MAX_SHAPES {
                self.shapes.truncate(before);
                self.room = 0;
                return;
            }
        }
    }

    /// Adds the pictures in one file. False = no room left.
    fn add(&mut self, f: &impl FileExt, made: &Made) -> bool {
        let (file, mut room) = (self.files.len(), self.room);
        let (w, h) = drawn(made.size, made.drawn);
        let whole = images(f, made.size, &mut room, |i, room| {
            let Some(left) = room.checked_sub((w * h) as usize) else { return false };
            *room = left;
            let s = Shape::new(file, &i, made.drawn);
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (s.w, s.h, s.hot, &s.px).hash(&mut h);
            if self.seen.insert(h.finish()) {
                self.shapes.push(s);
            }
            true
        });
        self.room = room;
        whole
    }

    /// None = not sure, also when `left` wasn't enough to look everywhere.
    fn find(&self, shot: &Shot, at: Area, left: &mut usize) -> Option<CursorImage> {
        let mut found: Vec<(f32, &Shape)> = self.shapes.iter().filter_map(|s| Some((s.on(shot, at, left)?, s))).collect();
        if *left == 0 {
            return None;
        }
        // An arrow is also part of the same arrow with a badge: the one that explains most is right.
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        let (score, best) = *found.first()?;
        // Equally good, as when the edge of the display hides the difference. Pictures of one
        // animation may be mixed up.
        if found[1..].iter().any(|(s, o)| *s >= score && o.file != best.file) {
            return None;
        }
        Some(best.image())
    }
}

/// A picture as stored in a theme: premultiplied B, G, R, A.
struct Stored {
    w: u32,
    h: u32,
    hot: (u32, u32),
    px: Vec<u8>,
}

/// Opens a regular file. Anything else, such as a pipe, could block.
fn open(path: &Path) -> Option<File> {
    let f = File::options().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
    f.metadata().is_ok_and(|m| m.is_file()).then_some(f)
}

/// Gives `each` the pictures of `size` in an Xcursor file. Reads only those: files hold many sizes.
/// Every read takes from `room`; false = that, or `each`, ended it.
fn images(f: &impl FileExt, size: (u32, u32), room: &mut usize, mut each: impl FnMut(Stored, &mut usize) -> bool) -> bool {
    const IMAGE: u32 = 0xfffd_0002;
    const HEAD: usize = 36;
    let read = |at: u64, len: usize| {
        let mut b = vec![0; len];
        f.read_exact_at(&mut b, at).ok().map(|()| b)
    };
    let numbers = |b: Vec<u8>| b.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect::<Vec<u32>>();
    let (w, h) = size;
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return true;
    }
    let Some(head) = read(0, 16).filter(|b| b.starts_with(b"Xcur")).map(numbers) else { return true };
    for i in 0..head[3] as u64 {
        // A shortened file ends the list, and anything else in it isn't a picture.
        let Some(e) = read(head[1] as u64 + i * 12, 12).map(numbers) else { return true };
        let Some(left) = room.checked_sub(ENTRY) else { return false };
        *room = left;
        if e[0] != IMAGE {
            continue;
        }
        let at = e[2] as u64;
        let Some(p) = read(at, HEAD).map(numbers).filter(|p| p[0] == HEAD as u32 && (p[4], p[5]) == size) else { continue };
        let Some(left) = room.checked_sub((w * h) as usize) else { return false };
        *room = left;
        let Some(px) = read(at + HEAD as u64, (w * h * 4) as usize) else { continue };
        if !each(Stored { w, h, hot: (p[6].min(w - 1), p[7].min(h - 1)), px }, room) {
            return false;
        }
    }
    true
}

/// The size on the display of a picture of `size`.
fn drawn(size: (u32, u32), scale: f64) -> (u32, u32) {
    let to = |v: u32| ((v as f64 * scale).round() as u32).clamp(1, MAX_SIDE * 4);
    (to(size.0), to(size.1))
}

impl Shape {
    fn new(file: usize, i: &Stored, drawn: f64) -> Shape {
        let (w, h) = self::drawn((i.w, i.h), drawn);
        let px = if (w, h) == (i.w, i.h) { i.px.clone() } else { resize(i, w, h) };
        let hot = |v: u32, max: u32| ((v as f64 * drawn).round() as i32).min(max as i32 - 1);
        let mut tests: Vec<Test> = px
            .chunks_exact(4)
            .enumerate()
            .filter(|(_, p)| p[3] > 0)
            .map(|(n, p)| {
                let behind = 255 - p[3] as i32;
                let c = [p[0], p[1], p[2]].map(i32::from);
                Test {
                    x: (n as u32 % w) as i32,
                    y: (n as u32 / w) as i32,
                    low: c.map(|c| (c - TOLERANCE).max(0) as u8),
                    high: c.map(|c| (c + behind + TOLERANCE).min(255) as u8),
                    light: (p[3] >= 200).then_some((c.iter().sum::<i32>() / 3) as u8),
                }
            })
            .collect();
        // The darkest and the brightest first, in turns: one of them rules out most places at once.
        tests.sort_by_key(|t| t.light.map_or(256, |l| l.min(255 - l) as u32));
        let (mut dark, mut rest): (Vec<_>, Vec<_>) = tests.into_iter().partition(|t| t.light.is_some_and(|l| l < 128));
        let mut tests = Vec::with_capacity(dark.len() + rest.len());
        dark.reverse();
        rest.reverse();
        while !(dark.is_empty() && rest.is_empty()) {
            tests.extend(dark.pop());
            tests.extend(rest.pop());
        }
        Shape { file, w, h, hot: (hot(i.hot.0, w), hot(i.hot.1, h)), px, tests }
    }

    /// How much of `shot` this cursor explains, where it fits best. None = it isn't there.
    fn on(&self, shot: &Shot, at: Area, left: &mut usize) -> Option<f32> {
        let mut best = None;
        for y in at.top.max(0)..=at.bottom.min(shot.h - 1) {
            for x in at.left.max(0)..=at.right.min(shot.w - 1) {
                if *left == 0 {
                    return None;
                }
                if let Some(s) = self.at(shot, (x - self.hot.0, y - self.hot.1), left) {
                    best = Some(s.max(best.unwrap_or(0.0)));
                }
            }
        }
        best
    }

    fn at(&self, shot: &Shot, (left, top): (i32, i32), work: &mut usize) -> Option<f32> {
        let seen = |t: &Test| {
            let (x, y) = (left + t.x, top + t.y);
            (x >= 0 && y >= 0 && x < shot.w && y < shot.h).then(|| shot.bgr[(y * shot.w + x) as usize])
        };
        let fits = |t: &Test, c: [u8; 3]| (0..3).all(|i| (t.low[i]..=t.high[i]).contains(&c[i]));
        let wrong = self.tests.iter().position(|t| !seen(t).is_none_or(|c| fits(t, c)));
        *work = work.saturating_sub(wrong.map_or(self.tests.len(), |n| n + 1));
        if wrong.is_some() {
            return None;
        }
        let (mut score, mut lights) = (0.0, Vec::new());
        for t in self.tests.iter().filter(|t| seen(t).is_some()) {
            score += (0..3).map(|i| (256.0 / (t.high[i] as f32 - t.low[i] as f32 + 1.0)).log2()).sum::<f32>();
            lights.extend(t.light);
        }
        let (min, max) = (*lights.iter().min()?, *lights.iter().max()?);
        let near = |v: u8| lights.iter().filter(|l| l.abs_diff(v) <= 32).count();
        (max - min >= 96 && near(min) >= CONTRAST && near(max) >= CONTRAST).then_some(score)
    }

    fn image(&self) -> CursorImage {
        CursorImage { w: self.w, h: self.h, hot_x: self.hot.0 as u32, hot_y: self.hot.1 as u32, bgra: straight(&self.px) }
    }
}

/// From premultiplied to straight alpha.
pub fn straight(px: &[u8]) -> Vec<u8> {
    px.chunks_exact(4)
        .flat_map(|p| {
            let a = p[3] as u32;
            let un = |c: u8| (c as u32 * 255 + a / 2).checked_div(a).unwrap_or(0).min(255) as u8;
            [un(p[0]), un(p[1]), un(p[2]), p[3]]
        })
        .collect()
}

/// As a GPU draws a texture at another size (linear filter, clamped at the edges).
fn resize(i: &Stored, w: u32, h: u32) -> Vec<u8> {
    // For each target pixel: the two source pixels and the share of the second.
    let axis = |from: u32, to: u32| -> Vec<(usize, usize, f32)> {
        (0..to)
            .map(|n| {
                let c = (n as f32 + 0.5) * from as f32 / to as f32 - 0.5;
                let last = from as i32 - 1;
                let a = c.floor() as i32;
                (a.clamp(0, last) as usize, (a + 1).clamp(0, last) as usize, c - c.floor())
            })
            .collect()
    };
    let (xs, ys) = (axis(i.w, w), axis(i.h, h));
    let at = |x: usize, y: usize, c: usize| i.px[(y * i.w as usize + x) * 4 + c] as f32;
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for &(y0, y1, fy) in &ys {
        for &(x0, x1, fx) in &xs {
            for c in 0..4 {
                let row = |y| at(x0, y, c) * (1.0 - fx) + at(x1, y, c) * fx;
                out.push((row(y0) * (1.0 - fy) + row(y1) * fy).round() as u8);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cursor from rows of text: `#` black, `o` white, `:` half-transparent black,
    /// `'` the end of a shadow.
    fn stored(rows: &[&str], hot: (u32, u32)) -> Stored {
        let px = rows.iter().flat_map(|r| r.chars()).flat_map(|c| match c {
            '#' => [0, 0, 0, 255],
            'o' => [255, 255, 255, 255],
            ':' => [0, 0, 0, 128],
            '\'' => [0, 0, 0, 2],
            _ => [0; 4],
        });
        Stored { w: rows[0].len() as u32, h: rows.len() as u32, hot, px: px.collect() }
    }

    fn made(side: u32, drawn: f64) -> Made {
        Made { size: (side, side), drawn }
    }

    fn anywhere(t: &mut Themes, m: Made, shot: &Shot) -> Option<CursorImage> {
        t.search(&[m], shot, Area { left: 0, top: 0, right: shot.w - 1, bottom: shot.h - 1 })
    }

    fn arrow() -> Stored {
        stored(&["##......", "#o#.....", "#oo#....", "#ooo#...", "#oooo#..", "#ooooo#.", "#oo#:...", "##:'...."], (0, 0))
    }
    /// The same arrow with a badge.
    fn copy() -> Stored {
        stored(&["##......", "#o#.....", "#oo#....", "#ooo#...", "#oooo#..", "#ooooo#.", "#oo#:.oo", "##:...##"], (0, 0))
    }
    fn beam() -> Stored {
        stored(&["...##...", "..#oo#..", "..#oo#..", "..#oo#..", "..#oo#..", "..#oo#..", "..#oo#..", "...##..."], (4, 4))
    }

    fn file(images: &[Stored]) -> Vec<u8> {
        let n = images.len() as u32;
        let mut d = b"Xcur".to_vec();
        let put = |v: &[u32]| v.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        d.extend(put(&[16, 0x10000, n]));
        let mut at = 16 + n * 12;
        for i in images {
            d.extend(put(&[0xfffd_0002, i.w, at]));
            at += 36 + i.w * i.h * 4;
        }
        for i in images {
            d.extend(put(&[36, 0xfffd_0002, i.w, 1, i.w, i.h, i.hot.0, i.hot.1, 50]));
            d.extend(&i.px);
        }
        d
    }

    struct Dir(PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `Main` (arrow, copy) inherits from `Base` (beam); `Other` isn't related to them.
    fn themes(test: &str) -> (Dir, Themes) {
        let dir = std::env::temp_dir().join(format!("glide-theme-{test}-{}", std::process::id()));
        for (theme, name, images) in [("Main", "default", vec![arrow()]), ("Main", "copy", vec![copy()]), ("Base", "text", vec![beam()]), ("Other", "x", vec![other()])] {
            let d = dir.join(theme).join("cursors");
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(name), file(&images)).unwrap();
        }
        std::os::unix::fs::symlink("default", dir.join("Main/cursors/left_ptr")).unwrap();
        std::fs::write(dir.join("Main/index.theme"), "[Icon Theme]\nInherits = Base,Main\n").unwrap();
        let t = Themes::new(vec![dir.clone()], "Main".into());
        (Dir(dir), t)
    }
    fn other() -> Stored {
        stored(&["oooooooo", "o######o", "o######o", "o##oo##o", "o##oo##o", "o######o", "o######o", "oooooooo"], (4, 4))
    }

    /// A busy background with `i` drawn on it, its hotspot at `at`.
    fn screen(i: Option<&Stored>, at: (i32, i32), (w, h): (i32, i32), seed: u32) -> Shot {
        let mut bgr: Vec<[u8; 3]> = (0..w * h).map(|n| [1, 2, 3].map(|c| ((n as u32 * 7919 * c + seed).wrapping_mul(2654435761) >> 24) as u8)).collect();
        if let Some(i) = i {
            for (n, p) in i.px.chunks_exact(4).enumerate() {
                let (x, y) = (at.0 - i.hot.0 as i32 + n as i32 % i.w as i32, at.1 - i.hot.1 as i32 + n as i32 / i.w as i32);
                if x >= 0 && y >= 0 && x < w && y < h {
                    let b = &mut bgr[(y * w + x) as usize];
                    for c in 0..3 {
                        b[c] = (p[c] as f32 + b[c] as f32 * (255 - p[3]) as f32 / 255.0).round() as u8;
                    }
                }
            }
        }
        Shot { w, h, bgr }
    }

    #[test]
    fn finds_the_cursor_wherever_it_is() {
        let (_d, mut t) = themes("find");
        for (n, (cursor, hot)) in [(arrow(), (0, 0)), (copy(), (0, 0)), (beam(), (4, 4)), (other(), (4, 4))].into_iter().enumerate() {
            for at in [(20, 20), (5, 31), (33, 9)] {
                let img = anywhere(&mut t, made(8, 1.0), &screen(Some(&cursor), at, (48, 48), n as u32)).unwrap_or_else(|| panic!("cursor {n} at {at:?}"));
                assert_eq!((img.w, img.h, (img.hot_x, img.hot_y)), (8, 8, hot));
                assert_eq!(img.bgra, straight(&cursor.px), "cursor {n}");
            }
        }
    }

    /// The usual look, right where the pointer is.
    #[test]
    fn finds_the_cursor_where_it_should_be() {
        let (_d, mut t) = themes("near");
        let shot = screen(Some(&beam()), (20, 20), (48, 48), 5);
        let around = |x, y| Area { left: x - 2, top: y - 2, right: x + 2, bottom: y + 2 };
        assert!(t.find(&[made(8, 1.0)], &shot, around(21, 19)).is_some());
        assert!(t.find(&[made(8, 1.0)], &shot, around(30, 20)).is_none());
        assert!(t.find(&[made(8, 1.0)], &shot, around(-9, 99)).is_none(), "outside");
        assert!(t.find(&[made(8, 1.0)], &screen(Some(&other()), (20, 20), (48, 48), 5), around(20, 20)).is_none(), "a theme that isn't in use");
    }

    #[test]
    fn says_nothing_when_it_isnt_sure() {
        let (_d, mut t) = themes("unsure");
        assert!(anywhere(&mut t, made(8, 1.0), &screen(None, (0, 0), (48, 48), 1)).is_none(), "no cursor");
        for c in [0, 128, 255] {
            assert!(anywhere(&mut t, made(8, 1.0), &Shot { w: 48, h: 48, bgr: vec![[c; 3]; 48 * 48] }).is_none(), "an even background of {c}");
        }
        assert!(anywhere(&mut t, made(8, 1.0), &screen(Some(&arrow()), (42, 20), (48, 48), 1)).is_none(), "the edge hides where the badge would be");
        let mut unknown = arrow();
        unknown.px[(3 * 8 + 1) * 4..][..3].copy_from_slice(&[0, 0, 255]);
        assert!(anywhere(&mut t, made(8, 1.0), &screen(Some(&unknown), (20, 20), (48, 48), 1)).is_none(), "not in any theme");
        assert!(anywhere(&mut t, made(16, 1.0), &screen(Some(&arrow()), (20, 20), (48, 48), 1)).is_none(), "no picture of that size");
    }

    /// At 150% the desktop shrinks the picture made for 200%.
    #[test]
    fn finds_a_cursor_that_is_drawn_smaller() {
        let (_d, mut t) = themes("scaled");
        // Large enough to keep opaque pixels: each one of the arrow becomes 4x4.
        let big = |i: &Stored| {
            let px = (0..32 * 32).flat_map(|n| i.px[((n / 32 / 4) * 8 + n % 32 / 4) * 4..][..4].to_vec()).collect();
            Stored { w: 32, h: 32, hot: (i.hot.0 * 4, i.hot.1 * 4), px }
        };
        std::fs::write(_d.0.join("Main/cursors/default"), file(&[arrow(), big(&arrow())])).unwrap();
        let drawn = Stored { w: 24, h: 24, hot: (0, 0), px: resize(&big(&arrow()), 24, 24) };
        let img = anywhere(&mut t, made(32, 0.75), &screen(Some(&drawn), (30, 30), (72, 72), 3)).unwrap();
        assert_eq!((img.w, img.h), (24, 24));
    }

    #[test]
    fn resizing_keeps_even_areas_and_blends_edges() {
        let i = Stored { w: 4, h: 1, hot: (0, 0), px: [[0u8; 4], [0; 4], [200; 4], [200; 4]].concat() };
        assert_eq!(resize(&i, 2, 1), [[0u8; 4], [200; 4]].concat());
        assert_eq!(resize(&i, 3, 1), [[0u8; 4], [100; 4], [200; 4]].concat());
        assert_eq!(resize(&i, 4, 1), i.px);
    }

    /// The pictures in a file, and whether that was all.
    fn pictures(f: &Path, size: (u32, u32), mut room: usize) -> (Vec<Stored>, bool) {
        let mut out = Vec::new();
        let all = images(&open(f).unwrap(), size, &mut room, |i, _| {
            out.push(i);
            true
        });
        (out, all)
    }

    #[test]
    fn huge_themes_and_odd_files_end_early() {
        let (dir, mut t) = themes("limits");
        let f = dir.0.join("Main/cursors/default");
        // A list with the same picture over and over: every one counts.
        let mut d = file(&[arrow()]);
        let entry = d[16..28].to_vec();
        d[12..16].copy_from_slice(&1000u32.to_le_bytes());
        d.splice(16..28, std::iter::repeat_n(entry, 1000).flatten());
        let at = (16 + 12 * 1000u32).to_le_bytes();
        (0..1000).for_each(|n| d[16 + n * 12 + 8..][..4].copy_from_slice(&at));
        std::fs::write(&f, &d).unwrap();
        assert_eq!(pictures(&f, (8, 8), MAX_PIXELS).0.len(), 1000);
        let (some, all) = pictures(&f, (8, 8), 10 * (ENTRY + 64));
        assert_eq!((some.len(), all), (10, false));
        // A theme that doesn't fit isn't used in part.
        let m = made(8, 1.0);
        let mut set = Set { shapes: Vec::new(), seen: HashSet::new(), files: HashSet::new(), all: false, room: 5000 };
        set.load(&[dir.0.join("Other/cursors")], &m);
        assert_eq!(set.shapes.len(), 1);
        set.load(&[dir.0.join("Base/cursors"), dir.0.join("Main/cursors")], &m);
        assert_eq!((set.shapes.len(), set.room), (1, 0));
        // Pipes, which would block, instead of files.
        for p in [&f, &dir.0.join("Main/index.theme")] {
            std::fs::remove_file(p).unwrap();
            let c = std::ffi::CString::new(p.to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            assert!(open(p).is_none());
        }
        assert!(anywhere(&mut t, m, &screen(Some(&copy()), (20, 20), (48, 48), 1)).is_some(), "the rest still works");
    }

    /// Nearly invisible pictures fit everywhere, so every pixel is compared at every place.
    #[test]
    fn a_theme_that_fits_everywhere_ends_the_search() {
        let (dir, mut t) = themes("faint");
        let faint = |n: usize| Stored { w: 8, h: 8, hot: (0, 0), px: (0..64).flat_map(|p| [0, 0, 0, if p == n { 2 } else { 1 }]).collect() };
        std::fs::write(dir.0.join("Main/cursors/faint"), file(&(0..64).map(faint).collect::<Vec<_>>())).unwrap();
        let (m, shot) = (made(8, 1.0), screen(Some(&arrow()), (20, 20), (48, 48), 1));
        let everywhere = Area { left: 0, top: 0, right: 47, bottom: 47 };
        let mut left = MAX_COMPARED;
        assert!(t.find_within(&[m], &shot, everywhere, &mut left).is_some(), "enough for this one");
        let needed = MAX_COMPARED - left;
        assert!(needed > 64 * 48 * 48 * 60);
        assert!(t.find_within(&[m], &shot, everywhere, &mut (needed / 2)).is_none(), "not everything was looked at: not sure");
    }

    #[test]
    fn broken_files_are_harmless() {
        let (dir, _) = themes("broken");
        let images = |d: &[u8], size| {
            std::fs::write(dir.0.join("f"), d).unwrap();
            pictures(&dir.0.join("f"), size, MAX_PIXELS).0
        };
        let good = file(&[arrow()]);
        assert_eq!(images(&good, (8, 8)).len(), 1);
        for n in 0..good.len() {
            assert!(images(&good[..n], (8, 8)).is_empty(), "cut at {n}");
        }
        for at in (0..64).step_by(4) {
            for v in [0u32, 1, 0x7fff_ffff, u32::MAX] {
                let mut d = good.clone();
                d[at..at + 4].copy_from_slice(&v.to_le_bytes());
                images(&d, (8, 8)).iter().for_each(|i| drop(Shape::new(0, i, 1.5)));
            }
        }
    }
}
