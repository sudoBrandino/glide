//! What the viewer was told about the cursor: positions and shapes, sent only when they change,
//! with each shape sent once per scale and referred to afterwards (CursorShapeRef).

use super::input::{normalize, PxRect};
use super::video::{fit_cursor, CursorImage};
use crate::cursor::{MAX_BYTES, MAX_SHAPES};
use crate::net::Sender;
use crate::protocol::HostMsg;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

/// Least time between two CursorPos messages, so a fast mouse on a high refresh-rate display
/// doesn't flood the connection.
pub const POS_INTERVAL: Duration = Duration::from_millis(4);

/// The connection is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gone;

/// Identifies a cursor picture: a hash of it.
pub fn image_key(img: &CursorImage) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (img.w, img.h, img.hot_x, img.hot_y, &img.bgra).hash(&mut h);
    h.finish()
}

/// Remember exactly the definitions that fit in the viewer's cache (§3). An earlier or
/// later reset here could send references to images the viewer has already discarded.
pub(crate) struct Shapes<K> {
    ids: HashMap<(K, u32), u32>,
    bytes: usize,
    next_id: u32,
    last: Option<(K, u32)>,
}

impl<K: Copy + Eq + Hash> Shapes<K> {
    pub(crate) fn new() -> Self {
        Self { ids: HashMap::new(), bytes: 0, next_id: 1, last: None }
    }

    pub(crate) fn update(&mut self, key: K, scale: f32, image: impl FnOnce() -> Option<CursorImage>) -> Option<HostMsg> {
        let k = (key, scale.to_bits());
        if self.last == Some(k) {
            return None;
        }
        let msg = match self.ids.get(&k) {
            Some(&shape_id) => HostMsg::CursorShapeRef { shape_id },
            None => {
                let img = fit_cursor(image()?, scale);
                if self.ids.len() >= MAX_SHAPES || self.bytes + img.bgra.len() > MAX_BYTES {
                    self.ids.clear();
                    self.bytes = 0;
                }
                let shape_id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1).max(1);
                self.ids.insert(k, shape_id);
                self.bytes += img.bgra.len();
                HostMsg::CursorShape { shape_id, w: img.w as u16, h: img.h as u16, hot_x: img.hot_x as u16, hot_y: img.hot_y as u16, bgra: img.bgra }
            }
        };
        self.last = Some(k);
        Some(msg)
    }
}

pub struct CursorOut {
    tx: Sender,
    shapes: Shapes<u64>,
    last_pos: Option<(f32, f32, bool)>,
    last_pos_at: Option<Instant>,
}

impl CursorOut {
    pub fn new(tx: Sender) -> CursorOut {
        CursorOut { tx, shapes: Shapes::new(), last_pos: None, last_pos_at: None }
    }

    /// How long to hold back the next position; a newer one may replace it meanwhile.
    pub fn pos_wait(&self) -> Duration {
        self.last_pos_at.map_or(Duration::ZERO, |t| (t + POS_INTERVAL).saturating_duration_since(Instant::now()))
    }

    /// Sends `img` (whose `image_key` is `key`) scaled by `scale`.
    pub fn shape(&mut self, key: u64, img: &CursorImage, scale: f32) -> Result<(), Gone> {
        if let Some(msg) = self.shapes.update(key, scale, || Some(img.clone())) {
            self.send(&msg)?;
        }
        Ok(())
    }

    /// Sends the position (desktop pixels) if it changed.
    pub fn pos(&mut self, x: i32, y: i32, showing: bool, out: PxRect) -> Result<(), Gone> {
        let (nx, ny, inside) = normalize(x, y, out);
        let pos = (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0), showing && inside);
        if self.last_pos == Some(pos) {
            return Ok(());
        }
        self.last_pos = Some(pos);
        self.last_pos_at = Some(Instant::now());
        self.send(&HostMsg::CursorPos { x: pos.0, y: pos.1, visible: pos.2 })
    }

    fn send(&mut self, m: &HostMsg) -> Result<(), Gone> {
        match self.tx.send_plaintext(&m.encode()) {
            Err(_) if self.tx.is_closed() => Err(Gone),
            Err(_) => {
                // It isn't allowed now (`gate`): the viewer knows none of it.
                self.shapes = Shapes { next_id: self.shapes.next_id, ..Shapes::new() };
                self.last_pos = None;
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Option<CursorImage> {
        Some(CursorImage { w: 2, h: 2, hot_x: 1, hot_y: 0, bgra: vec![255; 16] })
    }

    #[test]
    fn cursor_references_follow_scale_and_successful_reads() {
        let mut s = Shapes::new();
        assert!(s.update(7, 1.0, || None).is_none());
        assert!(matches!(s.update(7, 1.0, image), Some(HostMsg::CursorShape { shape_id: 1, w: 2, .. })));
        assert!(s.update(7, 1.0, || panic!()).is_none());
        assert!(matches!(s.update(7, 0.5, image), Some(HostMsg::CursorShape { shape_id: 2, w: 1, .. })));
        assert!(matches!(s.update(7, 1.0, || panic!()), Some(HostMsg::CursorShapeRef { shape_id: 1 })));
        assert_eq!(s.bytes, 20);
    }

    #[test]
    fn cursor_resends_evicted_images() {
        let mut s = Shapes::new();
        for i in 0..MAX_SHAPES {
            assert!(matches!(s.update(i, 1.0, image), Some(HostMsg::CursorShape { .. })));
        }
        assert!(matches!(s.update(0, 1.0, image), Some(HostMsg::CursorShapeRef { .. })));
        s.update(MAX_SHAPES, 1.0, image);
        assert!(matches!(s.update(0, 1.0, image), Some(HostMsg::CursorShape { .. })));
        s.bytes = MAX_BYTES;
        s.update(1, 1.0, image);
        assert!(matches!(s.update(0, 1.0, image), Some(HostMsg::CursorShape { .. })));
        assert_eq!(s.bytes, 32);
    }
}
