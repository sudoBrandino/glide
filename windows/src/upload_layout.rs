pub(crate) struct UploadLayout {
    pub row_bytes: usize,
    pub uv_offset: usize,
}

/// Bytes accessible from the top scan line of a locked buffer.
pub(crate) fn locked_scan_len(start: usize, len: usize, scan: usize) -> Option<usize> {
    if start == 0 || scan < start {
        return None;
    }
    start.checked_add(len)?.checked_sub(scan)
}

/// Validate the copied rows and compute the UV offset from the full luma height.
pub(crate) fn validate_upload_layout(
    (width, height): (usize, usize),
    plane_height: usize,
    bytes_per_px: usize,
    pitch: usize,
    len: usize,
    planar: bool,
) -> Option<UploadLayout> {
    if width == 0 || height == 0 || height > plane_height
        || (planar && (!width.is_multiple_of(2) || !height.is_multiple_of(2)))
    {
        return None;
    }
    let row_bytes = width.checked_mul(bytes_per_px)?;
    if row_bytes == 0 || pitch < row_bytes {
        return None;
    }
    let (uv_offset, last_row) = if planar {
        let uv_offset = pitch.checked_mul(plane_height)?;
        (uv_offset, uv_offset.checked_add((height / 2 - 1).checked_mul(pitch)?)?)
    } else {
        (0, (height - 1).checked_mul(pitch)?)
    };
    let end = last_row.checked_add(row_bytes)?;
    (end <= len && end <= isize::MAX as usize).then_some(UploadLayout { row_bytes, uv_offset })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_locked_scan_line_bounds() {
        assert_eq!(locked_scan_len(100, 20, 104), Some(16));
        assert_eq!(locked_scan_len(100, 20, 99), None);
        assert_eq!(locked_scan_len(100, 20, 121), None);
        assert_eq!(locked_scan_len(0, 20, 4), None);
        assert_eq!(locked_scan_len(usize::MAX - 2, 4, usize::MAX - 1), None);
    }

    #[test]
    fn rejects_overflowing_upload_spans() {
        assert!(validate_upload_layout((usize::MAX, 2), 2, 2, 4, usize::MAX, false).is_none());
        assert!(validate_upload_layout((2, 2), 2, 1, usize::MAX / 2 + 1, usize::MAX, true).is_none());
        assert!(validate_upload_layout((2, 3), 3, 1, usize::MAX, usize::MAX, false).is_none());
        assert!(validate_upload_layout((2, 2), 2, 1, usize::MAX, usize::MAX, false).is_none());
        assert!(validate_upload_layout((2, 2), 2, 1, isize::MAX as usize, usize::MAX, false).is_none());
    }

    #[test]
    fn validates_planar_crop_and_full_luma_height() {
        let layout = validate_upload_layout((4, 4), 5, 2, 12, 80, true).unwrap();
        assert_eq!((layout.row_bytes, layout.uv_offset), (8, 60));
        assert!(validate_upload_layout((4, 4), 5, 2, 12, 79, true).is_none());
        assert!(validate_upload_layout((5, 4), 5, 2, 12, 96, true).is_none());
        assert!(validate_upload_layout((4, 5), 5, 2, 12, 96, true).is_none());
        assert!(validate_upload_layout((4, 4), 3, 2, 12, 96, true).is_none());
    }

    #[test]
    fn validates_packed_rows_and_pitch() {
        let layout = validate_upload_layout((3, 3), 3, 4, 16, 44, false).unwrap();
        assert_eq!((layout.row_bytes, layout.uv_offset), (12, 0));
        assert!(validate_upload_layout((3, 3), 3, 4, 16, 43, false).is_none());
        assert!(validate_upload_layout((3, 3), 3, 4, 11, 44, false).is_none());
        assert!(validate_upload_layout((0, 3), 3, 4, 16, 44, false).is_none());
    }
}
