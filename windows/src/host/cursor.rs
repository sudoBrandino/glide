//! What the viewer was told about the cursor: positions and shapes, sent only when they change,
//! with each shape sent once per scale and referred to afterwards (CursorShapeRef).

use super::input::{normalize, PxRect};
use super::video::{fit_cursor, CursorImage};
use crate::net::Sender;
use crate::protocol::HostMsg;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

const MAX_CACHE: usize = 512;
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

pub struct CursorOut {
    tx: Sender,
    cache: HashMap<(u64, u32), u32>,
    next_id: u32,
    last_shape: Option<(u64, u32)>,
    last_pos: Option<(f32, f32, bool)>,
    last_pos_at: Option<Instant>,
}

impl CursorOut {
    pub fn new(tx: Sender) -> CursorOut {
        CursorOut { tx, cache: HashMap::new(), next_id: 1, last_shape: None, last_pos: None, last_pos_at: None }
    }

    /// How long to hold back the next position; a newer one may replace it meanwhile.
    pub fn pos_wait(&self) -> Duration {
        self.last_pos_at.map_or(Duration::ZERO, |t| (t + POS_INTERVAL).saturating_duration_since(Instant::now()))
    }

    /// Sends `img` (whose `image_key` is `key`) scaled by `scale`.
    pub fn shape(&mut self, key: u64, img: &CursorImage, scale: f32) -> Result<(), Gone> {
        let k = (key, scale.to_bits());
        if self.last_shape == Some(k) {
            return Ok(());
        }
        let msg = match self.cache.get(&k) {
            Some(&id) => HostMsg::CursorShapeRef { shape_id: id },
            None => {
                let img = fit_cursor(img.clone(), scale);
                if self.cache.len() >= MAX_CACHE {
                    self.cache.clear();
                }
                let id = self.next_id;
                self.next_id = self.next_id.wrapping_add(1).max(1);
                self.cache.insert(k, id);
                HostMsg::CursorShape { shape_id: id, w: img.w as u16, h: img.h as u16, hot_x: img.hot_x as u16, hot_y: img.hot_y as u16, bgra: img.bgra }
            }
        };
        self.last_shape = Some(k);
        self.send(&msg)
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
                self.cache.clear();
                (self.last_shape, self.last_pos) = (None, None);
                Ok(())
            }
            Ok(()) => Ok(()),
        }
    }
}
