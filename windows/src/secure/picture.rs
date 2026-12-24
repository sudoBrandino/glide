//! Pictures of the secure screens in the broker: from the screen's pixels to what an encoder takes.

/// The memory between helper and broker: room for the largest picture that §10.4 allows, 4 bytes a pixel.
pub const MEMORY: usize = 3840 * 2160 * 4;

/// Blue, green, red and one unused byte for each pixel, to NV12 with BT.709 colours in the limited range.
/// Width and height are even.
pub fn nv12(bgrx: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    let row = width * 4;
    assert!(width.is_multiple_of(2) && height.is_multiple_of(2) && bgrx.len() == row * height, "not a picture");
    out.clear();
    out.reserve(width * height * 3 / 2);
    // 16 bits after the point.
    out.extend(bgrx.as_chunks::<4>().0.iter().map(|[b, g, r, _]| ((11966 * i32::from(*r) + 40254 * i32::from(*g) + 4064 * i32::from(*b) + (16 << 16) + 32768) >> 16) as u8));
    if row == 0 {
        return;
    }
    for two in bgrx.chunks_exact(row * 2) {
        let (top, bottom) = two.split_at(row);
        for (a, b) in top.as_chunks::<8>().0.iter().zip(bottom.as_chunks::<8>().0) {
            let sum = |c: usize| i32::from(a[c]) + i32::from(a[c + 4]) + i32::from(b[c]) + i32::from(b[c + 4]);
            let (b, g, r) = (sum(0), sum(1), sum(2));
            // The sum of four pixels: two bits more.
            let part = |x: i32| ((x + (128 << 18) + (1 << 17)) >> 18) as u8;
            out.push(part(-6596 * r - 22189 * g + 28785 * b));
            out.push(part(28785 * r - 26145 * g - 2640 * b));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours() {
        // As in ITU-R BT.709, limited range.
        for ([r, g, b], [y, u, v]) in [
            ([0, 0, 0], [16, 128, 128]),
            ([255, 255, 255], [235, 128, 128]),
            ([255, 0, 0], [63, 102, 240]),
            ([0, 255, 0], [173, 42, 26]),
            ([0, 0, 255], [32, 240, 118]),
            ([128, 128, 128], [126, 128, 128]),
        ] {
            let mut out = vec![9; 3];
            nv12(&[b, g, r, 77].repeat(8), 4, 2, &mut out);
            assert_eq!(out, [[y; 8].as_slice(), &[u, v, u, v]].concat(), "{r} {g} {b}");
        }
    }

    #[test]
    fn every_pixel_has_its_place() {
        let (w, h) = (6, 4);
        let bgrx: Vec<u8> = (0..w * h).flat_map(|i| [(i * 10) as u8; 4]).collect();
        let mut out = vec![];
        nv12(&bgrx, w, h, &mut out);
        assert_eq!(out.len(), w * h * 3 / 2);
        assert!(out[..w * h].is_sorted() && out[0] == 16 && out[1] > out[0]);
        assert!(out[w * h..].iter().all(|c| *c == 128), "grey has no colour");
    }
}
