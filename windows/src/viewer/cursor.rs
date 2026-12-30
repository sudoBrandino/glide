//! Per-connection cursor shapes. Position/visibility updates are independent of the image.

use crate::cursor::{CursorImage, MAX_BYTES, MAX_CURSOR, MAX_SHAPES};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Default)]
pub(crate) struct CursorState {
    shapes: HashMap<u32, (u64, Arc<CursorImage>)>,
    bytes: usize,
    current: Option<u32>,
    // A host may redefine an id, including after eviction or reconnect. Native handles are
    // keyed by this local revision so they can never mask a replacement.
    revision: u64,
    pub(crate) visible: bool,
}

impl CursorState {
    pub(crate) fn new() -> Self {
        Self { visible: true, ..Self::default() }
    }

    pub(crate) fn reset(&mut self) {
        *self = Self { revision: self.revision, ..Self::new() };
    }

    pub(crate) fn image(&self) -> Option<(u64, Arc<CursorImage>)> {
        self.shapes.get(&self.current?).cloned()
    }

    /// Returns true when the viewer needs to redraw. A hidden change takes effect on show.
    pub(crate) fn define(&mut self, id: u32, mut image: CursorImage) -> bool {
        if !(1..=MAX_CURSOR).contains(&image.w) || !(1..=MAX_CURSOR).contains(&image.h)
            || image.bgra.len() != (image.w * image.h * 4) as usize
        {
            return false;
        }
        image.hot_x = image.hot_x.min(image.w - 1);
        image.hot_y = image.hot_y.min(image.h - 1);
        if let Some((_, old)) = self.shapes.get(&id) {
            if **old == image {
                return self.select(id);
            }
            self.bytes -= old.bgra.len();
        } else if self.shapes.len() >= MAX_SHAPES {
            self.shapes.clear();
            self.bytes = 0;
        }
        if self.bytes + image.bgra.len() > MAX_BYTES {
            self.shapes.clear();
            self.bytes = 0;
        }
        self.bytes += image.bgra.len();
        self.revision = self.revision.wrapping_add(1);
        self.shapes.insert(id, (self.revision, Arc::new(image)));
        self.current = Some(id);
        self.visible
    }

    pub(crate) fn select(&mut self, id: u32) -> bool {
        if self.current == Some(id) || !self.shapes.contains_key(&id) {
            return false;
        }
        self.current = Some(id);
        self.visible
    }

    /// The newest word counts, whichever display it is about (§13).
    pub(crate) fn show(&mut self, visible: bool) -> bool {
        std::mem::replace(&mut self.visible, visible) != visible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shape(n: u32) -> CursorImage {
        CursorImage { w: n, h: 1, hot_x: 0, hot_y: 0, bgra: vec![255; n as usize * 4] }
    }

    #[test]
    fn replace_pixels_or_hotspot_but_reuse_known_shapes() {
        let mut c = CursorState::new();
        assert!(c.define(7, shape(2)));
        let first = c.image().unwrap();
        assert!(!c.define(7, shape(2)));
        assert!(!c.select(7));
        assert!(!c.select(8));
        assert!(c.define(8, shape(1)));
        assert!(c.select(7));
        assert_eq!(c.image().unwrap().0, first.0);
        assert!(c.define(7, CursorImage { hot_x: 1, ..shape(2) }));
        assert_ne!(c.image().unwrap().0, first.0);
        assert!(c.define(7, shape(3)));
        assert_eq!(c.bytes, 16);
        let before = c.image().unwrap().0;
        c.reset();
        assert!(!c.select(7));
        assert!(c.define(7, shape(2)));
        assert_ne!(c.image().unwrap().0, before);
    }

    #[test]
    fn hidden_changes_are_ready_on_show_and_bad_shapes_leave_them_alone() {
        let mut c = CursorState::default();
        assert!(!c.define(1, shape(1)));
        assert!(!c.define(2, CursorImage { hot_x: 30, hot_y: 12, ..shape(3) }));
        assert!(!c.define(2, shape(0)));
        assert!(!c.define(2, shape(257)));
        assert!(!c.define(2, CursorImage { bgra: vec![], ..shape(1) }));
        assert!(c.show(true));
        let (_, image) = c.image().unwrap();
        assert_eq!((image.w, image.hot_x, image.hot_y), (3, 2, 0));
    }

    #[test]
    fn cache_limits_apply_to_replacements_too() {
        let mut c = CursorState::default();
        for i in 0..MAX_SHAPES as u32 {
            c.define(i, shape(1));
        }
        c.define(0, shape(2));
        assert_eq!(c.shapes.len(), MAX_SHAPES);
        c.define(MAX_SHAPES as u32, shape(1));
        assert_eq!(c.bytes, 4);
        assert!(!c.shapes.contains_key(&0));
        c.define(1, shape(1));
        c.bytes = MAX_BYTES;
        c.define(1, shape(2));
        assert_eq!((c.shapes.len(), c.bytes), (1, 8));
    }
}
