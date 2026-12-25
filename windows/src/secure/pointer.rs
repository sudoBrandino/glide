//! The pointer over the set-up window. Any program of the user can replace Windows' own ones, with a picture as large as a page,
//! and they look like that in every other program too.

/// "#" is black and "." is white. The tip is the first one.
const ARROW: [&str; 19] = [
    "#",
    "##",
    "#.#",
    "#..#",
    "#...#",
    "#....#",
    "#.....#",
    "#......#",
    "#.......#",
    "#........#",
    "#.........#",
    "#......#####",
    "#...#..#",
    "#..##..#",
    "#.#  #..#",
    "##   #..#",
    "#     #..#",
    "      #..#",
    "       ##",
];

/// For `CreateCursor`: a square of so many dots, and its two masks. As large as Windows' own, `size`, or a little smaller.
pub fn arrow(size: i32) -> (i32, Vec<u8>, Vec<u8>) {
    let times = (size / 32).clamp(1, 8) as usize;
    let size = 32 * times;
    let row = size / 8;
    // Where the screen stays, and what is white.
    let (mut stays, mut white) = (vec![0xFF; row * size], vec![0; row * size]);
    for (y, line) in ARROW.iter().enumerate() {
        for (x, c) in line.bytes().enumerate().filter(|(_, c)| *c != b' ') {
            for (y, x) in (0..times * times).map(|n| (y * times + n / times, x * times + n % times)) {
                let (byte, bit) = (y * row + x / 8, 0x80 >> (x % 8));
                stays[byte] &= !bit;
                if c == b'.' {
                    white[byte] |= bit;
                }
            }
        }
    }
    (size as i32, stays, white)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn as_large_as_windows_own() {
        for (asked, size) in [(0, 32), (32, 32), (48, 32), (64, 64), (96, 96), (10_000, 256)] {
            let (n, stays, white) = arrow(asked);
            assert_eq!((n, stays.len(), white.len()), (size, (size * size / 8) as usize, (size * size / 8) as usize));
            // Black or white where the screen doesn't stay, and nowhere else.
            assert!(stays.iter().zip(&white).all(|(s, w)| s & w == 0));
            let dots = |v: &[u8]| v.iter().map(|b| b.count_ones() as i32).sum::<i32>();
            let times = size / 32;
            let of = |c: char| ARROW.iter().flat_map(|l| l.chars()).filter(|x| *x == c).count() as i32 * times * times;
            assert_eq!((dots(&white), size * size - dots(&stays)), (of('.'), of('.') + of('#')));
            // The tip is where it points.
            assert_eq!((stays[0] & 0x80, white[0] & 0x80), (0, 0));
        }
    }
}
