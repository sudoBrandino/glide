//! Fingers and pens over the window, as the desktop reports them: `Event::Finger`, `Touched` and `Pen`.

use super::window::{Event, State};
use crate::pointer::{PenState, Phase, PEN_BARREL, PEN_BARREL_2, PEN_ERASER, PEN_IN_RANGE, PEN_NO_ROTATION, PEN_TOUCHES};
use crate::viewer::pointer::Finger;
use std::sync::Mutex;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::{wl_seat, wl_touch};
use wayland_client::{delegate_noop, event_created_child, Connection, Dispatch, QueueHandle, WEnum};
use wayland_protocols::wp::cursor_shape::v1::client::wp_cursor_shape_device_v1::{Shape, WpCursorShapeDeviceV1};
use wayland_protocols::wp::tablet::zv2::client::{
    zwp_tablet_manager_v2::ZwpTabletManagerV2,
    zwp_tablet_pad_dial_v2::ZwpTabletPadDialV2,
    zwp_tablet_pad_group_v2::{self, ZwpTabletPadGroupV2},
    zwp_tablet_pad_ring_v2::ZwpTabletPadRingV2,
    zwp_tablet_pad_strip_v2::ZwpTabletPadStripV2,
    zwp_tablet_pad_v2::{self, ZwpTabletPadV2},
    zwp_tablet_seat_v2::{self, ZwpTabletSeatV2},
    zwp_tablet_tool_v2::{self, ZwpTabletToolV2},
    zwp_tablet_v2::{self, ZwpTabletV2},
};

const BTN_STYLUS: u32 = 0x14b;
const BTN_STYLUS2: u32 = 0x14c;

#[derive(Default)]
pub struct Contacts {
    touch: Option<wl_touch::WlTouch>,
    /// Those that are down.
    fingers: Vec<i32>,
    /// The one on the window's own title bar or edges, the newest if there are several.
    on_frame: Option<i32>,
    /// The same for a pen.
    pen_on_frame: Option<ZwpTabletToolV2>,
    /// What the pointer looks like under each pen.
    looks: Vec<(ZwpTabletToolV2, WpCursorShapeDeviceV1)>,
}

impl Contacts {
    /// The computer has a touchscreen, or no longer.
    pub fn on_seat(&mut self, seat: &wl_seat::WlSeat, touch: bool, qh: &QueueHandle<State>) {
        if touch && self.touch.is_none() {
            self.touch = Some(seat.get_touch(qh, ()));
        }
        if let Some(t) = self.touch.take_if(|_| !touch) {
            t.release();
        }
    }
}

/// Pens are told about from now on, on desktops that know them.
pub fn ask_for_pens(globals: &GlobalList, seat: &wl_seat::WlSeat, qh: &QueueHandle<State>) {
    if let Ok(m) = globals.bind::<ZwpTabletManagerV2, _, _>(qh, 1..=1, ()) {
        m.get_tablet_seat(seat, qh, ());
    }
}

impl Dispatch<wl_touch::WlTouch, ()> for State {
    fn event(s: &mut Self, _: &wl_touch::WlTouch, ev: wl_touch::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        use wl_touch::Event as E;
        if let E::Down { serial, .. } | E::Up { serial, .. } = ev {
            s.clipboard_input(serial);
        }
        // Wayland has no pressure.
        let finger = |id: i32, phase, at| Event::Finger(Finger { key: id.into(), phase, at, pressure: 0 });
        match ev {
            E::Down { serial, surface, id, x, y, .. } => {
                if s.frame_enter(&surface, (x, y), qh).is_some() {
                    s.contacts.on_frame = Some(id);
                    return s.frame_pressed(serial, true, qh);
                }
                s.contacts.fingers.push(id);
                s.events.push(finger(id, Phase::Down, (x, y)));
            }
            E::Motion { id, x, y, .. } if s.contacts.on_frame == Some(id) => s.frame_moved((x, y), qh),
            E::Up { serial, id, .. } if s.contacts.on_frame == Some(id) => {
                s.contacts.on_frame = None;
                s.frame_pressed(serial, false, qh);
                s.frame_leave(qh);
            }
            E::Motion { id, x, y, .. } if s.contacts.fingers.contains(&id) => s.events.push(finger(id, Phase::Moved, (x, y))),
            E::Up { id, .. } if s.contacts.fingers.contains(&id) => {
                s.contacts.fingers.retain(|f| *f != id);
                s.events.push(finger(id, Phase::Up, (0.0, 0.0)));
                // GNOME 50 sends no frame after the last one until a finger comes down again.
                if s.contacts.fingers.is_empty() {
                    s.events.push(Event::Touched);
                }
            }
            E::Frame => s.events.push(Event::Touched),
            // The desktop made a gesture of its own out of them. No frame follows.
            E::Cancel => {
                if s.contacts.on_frame.take().is_some() {
                    s.frame_leave(qh);
                }
                let all = std::mem::take(&mut s.contacts.fingers);
                s.events.extend(all.into_iter().map(|id| finger(id, Phase::Cancelled, (0.0, 0.0))));
                s.events.push(Event::Touched);
            }
            _ => {}
        }
    }
}

/// A pen, or the eraser at its other end, as far as it has been described.
#[derive(Clone, Copy)]
pub struct Tool {
    state: PenState,
    at: (f64, f64),
    pressure: bool,
    /// It isn't a pen but a mouse of the tablet's.
    other: bool,
}

impl Default for Tool {
    fn default() -> Tool {
        Tool { state: PenState::GONE, at: (0.0, 0.0), pressure: false, other: false }
    }
}

impl Tool {
    /// Some = this moment is complete.
    fn on_event(&mut self, ev: zwp_tablet_tool_v2::Event) -> Option<Event> {
        use zwp_tablet_tool_v2::{ButtonState, Capability, Event as E, Type};
        let p = &mut self.state;
        let mut flag = |bit: u8, on: bool| p.flags = if on { p.flags | bit } else { p.flags & !bit };
        match ev {
            E::Type { tool_type: WEnum::Value(t) } => match t {
                Type::Eraser => flag(PEN_ERASER, true),
                Type::Finger | Type::Mouse | Type::Lens => self.other = true,
                _ => {}
            },
            E::Capability { capability: WEnum::Value(Capability::Pressure) } => self.pressure = true,
            E::ProximityIn { .. } => flag(PEN_IN_RANGE, true),
            E::ProximityOut => p.flags &= PEN_ERASER,
            E::Down { .. } => {
                flag(PEN_TOUCHES, true);
                if !self.pressure {
                    p.pressure = u16::MAX;
                }
            }
            E::Up => {
                flag(PEN_TOUCHES, false);
                p.pressure = 0;
            }
            E::Motion { x, y } => self.at = (x, y),
            // Also before it counts as touching.
            E::Pressure { pressure } => p.pressure = pressure.min(65535) as u16,
            E::Tilt { tilt_x, tilt_y } => (p.tilt_x, p.tilt_y) = (tilt_x.round().clamp(-90.0, 90.0) as i8, tilt_y.round().clamp(-90.0, 90.0) as i8),
            E::Rotation { degrees } => p.rotation = if degrees.is_finite() { (degrees.round() as i64).rem_euclid(360) as u16 } else { PEN_NO_ROTATION },
            E::Button { button: BTN_STYLUS, state, .. } => flag(PEN_BARREL, state == WEnum::Value(ButtonState::Pressed)),
            E::Button { button: BTN_STYLUS2, state, .. } => flag(PEN_BARREL_2, state == WEnum::Value(ButtonState::Pressed)),
            E::Frame { .. } if !self.other => {
                let pressure = if p.touches() { p.pressure } else { 0 };
                return Some(Event::Pen(PenState { pressure, ..*p }, self.at));
            }
            _ => {}
        }
        None
    }
}

impl Dispatch<ZwpTabletToolV2, Mutex<Tool>> for State {
    fn event(s: &mut Self, tool: &ZwpTabletToolV2, ev: zwp_tablet_tool_v2::Event, pen: &Mutex<Tool>, _: &Connection, qh: &QueueHandle<Self>) {
        use zwp_tablet_tool_v2::Event as E;
        if let E::Down { serial } | E::Button { serial, .. } = ev {
            s.clipboard_input(serial);
        }
        if s.contacts.pen_on_frame.as_ref() == Some(tool) {
            match ev {
                E::Motion { x, y } => s.frame_moved((x, y), qh),
                E::Down { serial } => s.frame_pressed(serial, true, qh),
                E::Up => s.frame_pressed(0, false, qh),
                E::ProximityOut | E::Removed => {
                    s.contacts.pen_on_frame = None;
                    s.frame_leave(qh);
                }
                _ => {}
            }
            if !matches!(ev, E::Removed) {
                return;
            }
        }
        match &ev {
            E::ProximityIn { serial, surface, .. } => {
                // Where on it comes next.
                let frame = s.frame_enter(surface, (-1.0, -1.0), qh);
                if let Some((_, look)) = s.contacts.looks.iter().find(|(t, _)| t == tool) {
                    look.set_shape(*serial, frame.unwrap_or(Shape::Crosshair));
                }
                if frame.is_some() {
                    s.contacts.pen_on_frame = Some(tool.clone());
                    return;
                }
            }
            E::Removed => {
                s.contacts.looks.retain(|(t, look)| {
                    if t == tool {
                        look.destroy();
                    }
                    t != tool
                });
                tool.destroy();
            }
            _ => {}
        }
        s.events.extend(pen.lock().unwrap().on_event(ev));
    }
}

impl Dispatch<ZwpTabletSeatV2, ()> for State {
    fn event(s: &mut Self, _: &ZwpTabletSeatV2, ev: zwp_tablet_seat_v2::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
        if let zwp_tablet_seat_v2::Event::ToolAdded { id } = ev {
            if let Some(look) = s.shapes.as_ref().map(|m| m.get_tablet_tool_v2(&id, qh, ())) {
                s.contacts.looks.push((id, look));
            }
        }
    }
    event_created_child!(State, ZwpTabletSeatV2, [
        zwp_tablet_seat_v2::EVT_TABLET_ADDED_OPCODE => (ZwpTabletV2, ()),
        zwp_tablet_seat_v2::EVT_TOOL_ADDED_OPCODE => (ZwpTabletToolV2, Mutex::new(Tool::default())),
        zwp_tablet_seat_v2::EVT_PAD_ADDED_OPCODE => (ZwpTabletPadV2, ()),
    ]);
}

impl Dispatch<ZwpTabletV2, ()> for State {
    fn event(_: &mut Self, t: &ZwpTabletV2, ev: zwp_tablet_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwp_tablet_v2::Event::Removed = ev {
            t.destroy();
        }
    }
}

// The buttons beside a tablet's surface aren't used; the desktop tells about them all the same.
impl Dispatch<ZwpTabletPadV2, ()> for State {
    fn event(_: &mut Self, p: &ZwpTabletPadV2, ev: zwp_tablet_pad_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwp_tablet_pad_v2::Event::Removed = ev {
            p.destroy();
        }
    }
    event_created_child!(State, ZwpTabletPadV2, [
        zwp_tablet_pad_v2::EVT_GROUP_OPCODE => (ZwpTabletPadGroupV2, ()),
    ]);
}

impl Dispatch<ZwpTabletPadGroupV2, ()> for State {
    fn event(_: &mut Self, _: &ZwpTabletPadGroupV2, _: zwp_tablet_pad_group_v2::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
    event_created_child!(State, ZwpTabletPadGroupV2, [
        zwp_tablet_pad_group_v2::EVT_RING_OPCODE => (ZwpTabletPadRingV2, ()),
        zwp_tablet_pad_group_v2::EVT_STRIP_OPCODE => (ZwpTabletPadStripV2, ()),
        zwp_tablet_pad_group_v2::EVT_DIAL_OPCODE => (ZwpTabletPadDialV2, ()),
    ]);
}

delegate_noop!(State: ZwpTabletManagerV2);
delegate_noop!(State: ignore ZwpTabletPadRingV2);
delegate_noop!(State: ignore ZwpTabletPadStripV2);
delegate_noop!(State: ignore ZwpTabletPadDialV2);

#[cfg(test)]
mod tests {
    use super::*;
    use zwp_tablet_tool_v2::{ButtonState, Capability, Event as E, Type};

    fn after(t: &mut Tool, events: Vec<E>) -> (PenState, (f64, f64)) {
        events.into_iter().for_each(|e| assert_eq!(t.on_event(e), None));
        match t.on_event(E::Frame { time: 0 }) {
            Some(Event::Pen(p, at)) => (p, at),
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn a_pen_draws() {
        let mut t = Tool::default();
        t.on_event(E::Capability { capability: WEnum::Value(Capability::Pressure) });
        // Going near it takes a tablet and a surface, which a test has none of.
        t.state.flags |= PEN_IN_RANGE;
        let (p, at) = after(&mut t, vec![E::Motion { x: 5.0, y: 6.5 }, E::Tilt { tilt_x: 30.4, tilt_y: -10.0 }, E::Pressure { pressure: 40 }]);
        assert_eq!((p.flags, p.pressure, p.tilt_x, p.tilt_y, p.rotation, at), (PEN_IN_RANGE, 0, 30, -10, PEN_NO_ROTATION, (5.0, 6.5)));
        let button = |state| E::Button { serial: 1, button: BTN_STYLUS, state: WEnum::Value(state) };
        let (p, _) = after(&mut t, vec![E::Down { serial: 1 }, E::Pressure { pressure: 32768 }, button(ButtonState::Pressed), E::Rotation { degrees: -90.0 }]);
        assert_eq!((p.flags, p.pressure, p.rotation), (PEN_IN_RANGE | PEN_TOUCHES | PEN_BARREL, 32768, 270));
        let (p, _) = after(&mut t, vec![button(ButtonState::Released), E::Up]);
        assert_eq!((p.flags, p.pressure), (PEN_IN_RANGE, 0));
        assert!(!after(&mut t, vec![E::ProximityOut]).0.in_range());
    }

    #[test]
    fn erasers_and_things_without_pressure() {
        let mut t = Tool::default();
        t.on_event(E::Type { tool_type: WEnum::Value(Type::Eraser) });
        t.state.flags |= PEN_IN_RANGE;
        let (p, _) = after(&mut t, vec![E::Down { serial: 1 }]);
        assert_eq!((p.flags, p.pressure), (PEN_IN_RANGE | PEN_TOUCHES | PEN_ERASER, u16::MAX));
        let (p, _) = after(&mut t, vec![E::Up, E::ProximityOut]);
        assert!(!p.in_range() && p.eraser(), "it stays an eraser");
        let mut mouse = Tool::default();
        mouse.on_event(E::Type { tool_type: WEnum::Value(Type::Mouse) });
        assert_eq!(mouse.on_event(E::Frame { time: 0 }), None);
    }
}
