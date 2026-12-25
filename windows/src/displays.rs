//! Mac display picker (docs/PROTOCOL.md §3.5), platform-independent: the host's display list,
//! identity matching to remember a display across reconnects, next/previous cycling, and the
//! labels and toasts the UI shows. `win::app` wires it to the menu, hotkeys and HUD.

use crate::protocol::{
    MacDisplay, DISPLAY_FLAG_BUILTIN, DISPLAY_FLAG_HIDPI, DISPLAY_FLAG_MAIN, DISPLAY_REASON_DEFAULT, DISPLAY_REASON_FALLBACK,
    DISPLAY_REASON_HOST, DISPLAY_REASON_RESTORED, DISPLAY_REASON_SELECTED, DISPLAY_REASON_UNAVAILABLE,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A display's stable identity, remembered in the config per host (`last_display`). `id` is the
/// volatile id it had; vendor/model/serial are the EDID numbers (0 = unknown).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct DisplayIdentity {
    pub id: u32,
    pub vendor: u32,
    pub model: u32,
    pub serial: u32,
    pub name: String,
}

impl DisplayIdentity {
    pub fn of(d: &MacDisplay) -> DisplayIdentity {
        DisplayIdentity { id: d.id, vendor: d.vendor, model: d.model, serial: d.serial, name: d.name.clone() }
    }

    fn same_hardware(&self, d: &MacDisplay) -> bool {
        d.vendor == self.vendor && d.model == self.model && d.serial == self.serial
    }

    /// The display in `list` this identity refers to (normative §3.5 rule, shared vectors): same
    /// id and hardware; else, with a serial, the same vendor/model/serial; else the same
    /// vendor/model without serial — by name too when vendor and model are unknown — preferring
    /// an equal name. "First" is list order.
    pub fn find(&self, list: &[MacDisplay]) -> Option<u32> {
        if let Some(d) = list.iter().find(|d| d.id == self.id && self.same_hardware(d)) {
            return Some(d.id);
        }
        if self.serial != 0 {
            return list.iter().find(|d| self.same_hardware(d)).map(|d| d.id);
        }
        let cands: Vec<&MacDisplay> = list
            .iter()
            .filter(|d| self.same_hardware(d) && (self.vendor != 0 || self.model != 0 || d.name == self.name))
            .collect();
        cands.iter().find(|d| d.name == self.name).or(cands.first()).map(|d| d.id)
    }
}

/// Display names kept for toasts about displays that went away (`DisplayState::names`).
const MAX_REMEMBERED_NAMES: usize = 512;

/// The host's displays for the current connection (from DisplayList).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DisplayState {
    /// The display being captured.
    pub streamed: u32,
    /// The session's selection; 0 = following the host's default.
    pub selected: u32,
    /// List order (left to right).
    pub displays: Vec<MacDisplay>,
    /// Every id → name seen in this connection, so a display that just went away can still be
    /// named in the toast.
    pub names: HashMap<u32, String>,
}

impl DisplayState {
    /// Returns true if the streamed display changed (false for a connection's first list).
    pub fn apply_list(&mut self, streamed: u32, selected: u32, displays: Vec<MacDisplay>) -> bool {
        // The list is host-supplied: keep the remembered names bounded (a real Mac has a handful
        // of displays per connection; a hostile host could send new ids forever).
        if self.names.len() + displays.len() > MAX_REMEMBERED_NAMES {
            self.names.clear();
        }
        for d in &displays {
            self.names.insert(d.id, d.name.clone());
        }
        self.selected = selected;
        self.displays = displays;
        self.stream(streamed)
    }

    /// `id` is streamed now. Returns true if that is another display than before.
    pub fn stream(&mut self, id: u32) -> bool {
        let before = std::mem::replace(&mut self.streamed, id);
        before != 0 && before != id
    }

    pub fn by_id(&self, id: u32) -> Option<&MacDisplay> {
        self.displays.iter().find(|d| d.id == id)
    }

    /// `“DELL U2723QE”`-style name for toasts, also for displays no longer listed
    /// (`display_name`: never blank).
    pub fn name(&self, id: u32) -> String {
        if let Some(i) = self.displays.iter().position(|d| d.id == id) {
            return display_name(&self.displays[i].name, Some(i + 1));
        }
        self.names.get(&id).map(|n| display_name(n, None)).unwrap_or_else(|| format!("display {id}"))
    }

    /// The next (`step` > 0) or previous display relative to the streamed one, wrapping around.
    /// None with fewer than two displays.
    pub fn cycle(&self, step: i32) -> Option<u32> {
        let n = self.displays.len() as i32;
        if n < 2 {
            return None;
        }
        let i = match self.displays.iter().position(|d| d.id == self.streamed) {
            Some(i) => (i as i32 + step).rem_euclid(n),
            None if step > 0 => 0,
            None => n - 1,
        };
        Some(self.displays[i as usize].id)
    }

    /// 1-based position of `id` in the list ("2/3" in toasts).
    pub fn position(&self, id: u32) -> Option<(usize, usize)> {
        self.displays.iter().position(|d| d.id == id).map(|i| (i + 1, self.displays.len()))
    }
}

/// What to call a display: its name without control and direction characters, or for one without a
/// name (no EDID name) its 1-based place in the list, `Display 2`, so the menu, toasts and connection
/// bar never show an empty gap. `Unnamed display` when the place isn't known (it is no longer listed).
pub fn display_name(name: &str, position: Option<usize>) -> String {
    // Not `util::shown_name`: it takes joined emoji apart.
    let text = crate::cloud::api::truncate_display(&crate::tailscale::clean_display(name), 128);
    match (text, position) {
        (n, _) if !n.is_empty() => n,
        (_, Some(i)) => format!("Display {i}"),
        (_, None) => "Unnamed display".into(),
    }
}

/// A name in the config file that people choose themselves: joined emoji stay whole, as in `display_name`.
pub fn de_name<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(crate::cloud::api::truncate_display(&crate::tailscale::clean_display(&String::deserialize(d)?), 128))
}

/// Menu label: `DELL U2723QE — 2560×1440 @ 59.94 Hz · main`. `position` = 1-based place in the
/// list (names a display without one).
pub fn label(d: &MacDisplay, position: usize) -> String {
    let mut s = format!("{} — {}×{}", display_name(&d.name, Some(position)), d.width, d.height);
    if d.flags & DISPLAY_FLAG_HIDPI != 0 {
        s.push_str(" HiDPI");
    }
    if d.refresh > 0 {
        let hz = d.refresh as f64 / 100.0;
        if d.refresh.is_multiple_of(100) {
            s.push_str(&format!(" @ {hz:.0} Hz"));
        } else {
            s.push_str(&format!(" @ {hz:.2} Hz"));
        }
    }
    if d.flags & DISPLAY_FLAG_MAIN != 0 {
        s.push_str(" · main");
    } else if d.flags & DISPLAY_FLAG_BUILTIN != 0 {
        s.push_str(" · built-in");
    }
    s
}

/// Longest display name the connection bar shows (in chars, `…` included).
const BAR_NAME_MAX: usize = 28;

/// Connection bar label: `mac · DELL U2723QE (2/3)` while the Mac has several displays and the
/// streamed one is listed, else just the host name. Long names are cut to keep the tab compact.
pub fn bar_label(host: &str, state: Option<&DisplayState>) -> String {
    let Some((st, (i, n))) = state.filter(|s| s.displays.len() >= 2).and_then(|s| Some((s, s.position(s.streamed)?))) else {
        return host.to_string();
    };
    // Never blank: a display without an EDID name is "Display 2".
    let name = st.name(st.streamed);
    let name = if name.chars().count() > BAR_NAME_MAX { format!("{}…", cut_chars(&name, BAR_NAME_MAX - 1).trim_end()) } else { name };
    format!("{host} · {name} ({i}/{n})")
}

/// The first `max` chars of `s`, backed off so the cut never separates a base char from what
/// renders with it: combining marks, variation selectors, emoji skin tones and tags, a zero-width
/// joiner sequence, or the second half of a flag. Not full grapheme segmentation (that needs
/// unicode-segmentation), but it covers what display names contain.
fn cut_chars(s: &str, max: usize) -> &str {
    let chars: Vec<(usize, char)> = s.char_indices().collect();
    if chars.len() <= max {
        return s;
    }
    let mut cut = max;
    while cut > 0 {
        let next = chars[cut].1;
        let prev = chars[cut - 1].1;
        let flag_half = is_regional(next) && chars[..cut].iter().rev().take_while(|(_, c)| is_regional(*c)).count() % 2 == 1;
        if is_extend(next) || prev == '\u{200D}' || flag_half {
            cut -= 1;
        } else {
            break;
        }
    }
    // One giant cluster: a plain char cut beats showing nothing.
    let cut = if cut == 0 { max } else { cut };
    &s[..chars[cut].0]
}

/// Chars that attach to the one before them (Grapheme_Cluster_Break Extend/ZWJ, the common ranges).
fn is_extend(c: char) -> bool {
    matches!(c as u32,
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05BD | 0x0610..=0x061A | 0x064B..=0x065F
        | 0x0900..=0x0903 | 0x093A..=0x094F | 0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E
        | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x200C | 0x200D | 0x20D0..=0x20FF | 0x3099 | 0x309A
        | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F | 0xE0100..=0xE01EF)
}

fn is_regional(c: char) -> bool {
    ('\u{1F1E6}'..='\u{1F1FF}').contains(&c)
}

/// What to send after a DisplayList: the remembered display, if it is listed and not already the
/// session's selection (only once per connection; the caller tracks that).
pub fn restore_choice(remembered: Option<&DisplayIdentity>, state: &DisplayState) -> Option<u32> {
    let id = remembered?.find(&state.displays)?;
    (state.selected != id).then_some(id)
}

/// How a DisplayChanged affects the remembered display: Some(Some(identity)) = remember it,
/// Some(None) = forget (back to automatic), None = leave it (only the viewer's own choices count).
pub fn remember_after(state: &DisplayState, display_id: u32, reason: u8, requested: u32) -> Option<Option<DisplayIdentity>> {
    if reason != DISPLAY_REASON_SELECTED {
        return None;
    }
    if requested == 0 {
        return Some(None);
    }
    state.by_id(display_id).map(|d| Some(DisplayIdentity::of(d)))
}

/// Toast for a DisplayChanged. `restoring` = the viewer re-selected its remembered display.
pub fn changed_toast(state: &DisplayState, display_id: u32, reason: u8, requested: u32, restoring: bool) -> String {
    let name = state.name(display_id);
    let pos = state.position(display_id).filter(|p| p.1 > 1).map(|(i, n)| format!(" ({i}/{n})")).unwrap_or_default();
    match reason {
        DISPLAY_REASON_SELECTED if restoring => format!("Showing “{name}” (remembered)"),
        DISPLAY_REASON_SELECTED if requested == 0 => format!("Display: automatic — “{name}”"),
        DISPLAY_REASON_SELECTED => format!("Display: “{name}”{pos}"),
        DISPLAY_REASON_UNAVAILABLE => format!("That display isn't available — still showing “{name}”"),
        DISPLAY_REASON_FALLBACK => format!("“{}” went away — showing “{name}”", state.name(requested)),
        DISPLAY_REASON_RESTORED => format!("“{name}” is back"),
        DISPLAY_REASON_HOST => format!("Display: “{name}” (chosen on that computer)"),
        DISPLAY_REASON_DEFAULT => format!("Display changed to “{name}”"),
        _ => format!("Display: “{name}”"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::*;

    fn vectors() -> serde_json::Value {
        serde_json::from_str(include_str!("../../docs/display-vectors.json")).unwrap()
    }

    fn entry(v: &serde_json::Value) -> MacDisplay {
        let u = |k: &str| v[k].as_u64().unwrap();
        let i = |k: &str| v[k].as_i64().unwrap() as i32;
        MacDisplay {
            id: u("id") as u32,
            flags: u("flags") as u8,
            x: i("x"),
            y: i("y"),
            width: u("width") as u16,
            height: u("height") as u16,
            pixel_width: u("pixel_width") as u16,
            pixel_height: u("pixel_height") as u16,
            refresh: u("refresh") as u16,
            vendor: u("vendor") as u32,
            model: u("model") as u32,
            serial: u("serial") as u32,
            name: v["name"].as_str().unwrap().to_string(),
        }
    }

    fn match_list() -> Vec<MacDisplay> {
        vectors()["match_list"].as_array().unwrap().iter().map(entry).collect()
    }

    fn by(list: &[MacDisplay], id: u32) -> MacDisplay {
        list.iter().find(|d| d.id == id).unwrap().clone()
    }

    #[test]
    fn a_switch_is_a_change_of_the_streamed_display() {
        let mut s = DisplayState::default();
        assert!(!s.apply_list(1, 0, vec![]), "the first list");
        assert!(!s.apply_list(1, 1, vec![]), "only the selection changed");
        assert!(s.apply_list(5, 5, vec![]));
        assert!(!s.stream(5), "DisplayChanged after its list");
        assert!(s.stream(1), "DisplayChanged without one");
        assert_eq!(s.streamed, 1);
    }

    #[test]
    fn identity_matching_vectors() {
        let v = vectors();
        let list = match_list();
        let cases = v["match"].as_array().unwrap();
        assert!(cases.len() >= 10);
        for c in cases {
            let w = &c["want"];
            let want = DisplayIdentity {
                id: w["id"].as_u64().unwrap() as u32,
                vendor: w["vendor"].as_u64().unwrap() as u32,
                model: w["model"].as_u64().unwrap() as u32,
                serial: w["serial"].as_u64().unwrap() as u32,
                name: w["name"].as_str().unwrap().into(),
            };
            let expect = c["expect"].as_u64().map(|x| x as u32);
            assert_eq!(want.find(&list), expect, "{}", c["what"]);
        }
    }

    #[test]
    fn messages_match_reference_bytes() {
        let v = vectors();
        let list = match_list();
        let unicode = MacDisplay {
            id: 11,
            flags: 9,
            x: -1,
            y: -2,
            width: 1,
            height: 2,
            pixel_width: 3,
            pixel_height: 4,
            refresh: 0,
            vendor: 1,
            model: 2,
            serial: 3,
            name: "Écran 日本".into(),
        };
        let host = |n: &str| -> Option<HostMsg> {
            Some(match n {
                "DisplayChanged" => HostMsg::DisplayChanged { display_id: 2, reason: DISPLAY_REASON_FALLBACK, requested: 5 },
                "DisplayChangedUnavailable" => {
                    HostMsg::DisplayChanged { display_id: 1, reason: DISPLAY_REASON_UNAVAILABLE, requested: 0xDEAD_BEEF }
                }
                "DisplayListBuiltin" => HostMsg::DisplayList { streamed: 1, selected: 0, displays: vec![by(&list, 1)] },
                "DisplayList" => HostMsg::DisplayList {
                    streamed: 5,
                    selected: 5,
                    displays: vec![by(&list, 1), by(&list, 9), by(&list, 5), by(&list, 6)],
                },
                "DisplayListEmpty" => HostMsg::DisplayList { streamed: 3, selected: 0, displays: vec![] },
                "DisplayListUnicode" => HostMsg::DisplayList { streamed: 11, selected: 11, displays: vec![unicode.clone()] },
                "HostStateAdminPrompt" => HostMsg::HostState { screen: HOST_SCREEN_ADMIN_PROMPT, access: 0 },
                "HostStateLockUsable" => HostMsg::HostState { screen: HOST_SCREEN_LOCK, access: HOST_ACCESS_SHOWN | HOST_ACCESS_INPUT },
                "HostStateDesktop" => HostMsg::HostState { screen: HOST_SCREEN_DESKTOP, access: HOST_ACCESS_SHOWN | HOST_ACCESS_INPUT },
                "HostStateUnsure" => HostMsg::HostState { screen: HOST_SCREEN_DESKTOP, access: HOST_ACCESS_SHOWN | HOST_ACCESS_INPUT | HOST_ACCESS_UNSURE },
                "HostTypeMac" => HostMsg::HostType(HostType::Mac),
                "HostTypeWindows" => HostMsg::HostType(HostType::Windows),
                "HostTypeLinux" => HostMsg::HostType(HostType::Linux),
                _ => return None,
            })
        };
        let client = |n: &str| match n {
            "SelectDisplay" => Some(ClientMsg::SelectDisplay { display_id: 2 }),
            "SelectDisplayAutomatic" => Some(ClientMsg::SelectDisplay { display_id: 0 }),
            _ => None,
        };
        let msgs = v["messages"].as_array().unwrap();
        for m in msgs {
            let name = m["name"].as_str().unwrap();
            let want = crate::util::unhex(m["hex"].as_str().unwrap());
            if let Some(h) = host(name) {
                assert_eq!(crate::util::hex(&h.encode()), crate::util::hex(&want), "{name}");
                assert_eq!(HostMsg::decode(want.clone()).unwrap(), h, "{name}");
                for n in 1..want.len() {
                    assert!(HostMsg::decode(want[..n].to_vec()).is_err(), "{name} truncated to {n}");
                }
            } else if let Some(c) = client(name) {
                assert_eq!(c.encode(), want, "{name}");
                assert_eq!(ClientMsg::decode(&want).unwrap(), c, "{name}");
                for n in 1..want.len() {
                    assert!(ClientMsg::decode(&want[..n]).is_err(), "{name} truncated to {n}");
                }
            } else {
                panic!("unknown display vector {name}");
            }
        }
        assert_eq!(CAP_DISPLAYS, 0x2000);
        for t in [0, 4, 255] {
            assert_eq!(HostMsg::decode(vec![MSG_HOST_TYPE, t, 9]).unwrap(), HostMsg::HostType(HostType::Unknown), "type {t} and an extra byte");
        }
    }

    fn state(streamed: u32, selected: u32, ids: &[u32]) -> DisplayState {
        let list = match_list();
        let mut s = DisplayState::default();
        s.apply_list(streamed, selected, ids.iter().map(|&i| by(&list, i)).collect());
        s
    }

    #[test]
    fn cycling_wraps_and_copes() {
        let s = state(5, 0, &[1, 9, 5, 6]);
        assert_eq!(s.cycle(1), Some(6));
        assert_eq!(s.cycle(-1), Some(9));
        let s = state(6, 6, &[1, 9, 5, 6]);
        assert_eq!(s.cycle(1), Some(1), "wraps to the first");
        let s = state(1, 0, &[1, 9, 5, 6]);
        assert_eq!(s.cycle(-1), Some(6), "wraps to the last");
        let s = state(42, 0, &[1, 5]);
        assert_eq!((s.cycle(1), s.cycle(-1)), (Some(1), Some(5)), "streamed display not listed");
        assert_eq!(state(1, 0, &[1]).cycle(1), None, "one display");
        assert_eq!(state(1, 0, &[]).cycle(-1), None);
        assert_eq!(state(5, 0, &[1, 9, 5, 6]).position(5), Some((3, 4)));
    }

    #[test]
    fn remembering_and_restoring() {
        let s = state(1, 0, &[1, 9, 5, 6]);
        // the viewer's own choice is remembered; automatic forgets; host/hot-plug changes don't count
        let dell = remember_after(&s, 5, DISPLAY_REASON_SELECTED, 5).unwrap().unwrap();
        assert_eq!(dell, DisplayIdentity::of(&by(&match_list(), 5)));
        assert_eq!(remember_after(&s, 1, DISPLAY_REASON_SELECTED, 0), Some(None));
        assert_eq!(remember_after(&s, 1, DISPLAY_REASON_FALLBACK, 5), None);
        assert_eq!(remember_after(&s, 6, DISPLAY_REASON_HOST, 6), None);
        assert_eq!(remember_after(&s, 1, DISPLAY_REASON_UNAVAILABLE, 5), None);
        // next connection: ids changed, the identity still finds it
        let mut next = state(1, 0, &[1, 9, 6]);
        let mut moved = by(&match_list(), 5);
        moved.id = 70;
        next.displays.push(moved);
        assert_eq!(restore_choice(Some(&dell), &next), Some(70));
        assert_eq!(restore_choice(None, &next), None);
        // already selected (e.g. the host kept it): nothing to send
        next.selected = 70;
        assert_eq!(restore_choice(Some(&dell), &next), None);
        // gone: leave the default alone
        assert_eq!(restore_choice(Some(&dell), &state(1, 0, &[1, 9])), None);
        // it's fine to re-select the streamed display (makes it an explicit selection)
        assert_eq!(restore_choice(Some(&DisplayIdentity::of(&by(&match_list(), 1))), &state(1, 0, &[1, 9])), Some(1));
    }

    #[test]
    fn labels_and_toasts() {
        let list = match_list();
        assert_eq!(label(&by(&list, 1), 1), "Built-in Retina Display — 1512×982 HiDPI @ 120 Hz · main");
        assert_eq!(label(&by(&list, 6), 4), "DELL U2723QE — 2560×1440 @ 59.94 Hz");
        let mut s = state(5, 5, &[1, 9, 5, 6]);
        assert_eq!(changed_toast(&s, 5, DISPLAY_REASON_SELECTED, 5, false), "Display: “DELL U2723QE” (3/4)");
        assert_eq!(changed_toast(&s, 5, DISPLAY_REASON_SELECTED, 5, true), "Showing “DELL U2723QE” (remembered)");
        assert_eq!(changed_toast(&s, 1, DISPLAY_REASON_SELECTED, 0, false), "Display: automatic — “Built-in Retina Display”");
        // fallback: the list no longer has the display that went away, the toast still names it
        s.apply_list(1, 5, vec![by(&list, 1), by(&list, 9)]);
        assert_eq!(changed_toast(&s, 1, DISPLAY_REASON_FALLBACK, 6, false), "“DELL U2723QE” went away — showing “Built-in Retina Display”");
        assert_eq!(changed_toast(&s, 9, DISPLAY_REASON_RESTORED, 9, false), "“Glide Virtual Display” is back");
        assert_eq!(changed_toast(&s, 1, DISPLAY_REASON_UNAVAILABLE, 77, false), "That display isn't available — still showing “Built-in Retina Display”");
        assert_eq!(changed_toast(&s, 9, DISPLAY_REASON_HOST, 9, false), "Display: “Glide Virtual Display” (chosen on that computer)");
        assert_eq!(changed_toast(&s, 1, DISPLAY_REASON_DEFAULT, 0, false), "Display changed to “Built-in Retina Display”");
        assert_eq!(s.name(12345), "display 12345");
    }

    #[test]
    fn connection_bar_label() {
        // one display (or none, or no list from an old host): just the host
        assert_eq!(bar_label("mac", None), "mac");
        assert_eq!(bar_label("mac", Some(&state(1, 0, &[]))), "mac");
        assert_eq!(bar_label("mac", Some(&state(1, 0, &[1]))), "mac");
        // several: the streamed display and its position
        assert_eq!(bar_label("mac", Some(&state(5, 5, &[1, 9, 5, 6]))), "mac · DELL U2723QE (3/4)");
        assert_eq!(bar_label("mac", Some(&state(1, 0, &[1, 9]))), "mac · Built-in Retina Display (1/2)");
        // the streamed display isn't listed (asleep): nothing to point at
        assert_eq!(bar_label("mac", Some(&state(42, 0, &[1, 9]))), "mac");
        // long names are cut to 28 chars with an ellipsis, no dangling space
        let mut s = state(1, 0, &[1, 9]);
        s.displays[0].name = "An Extremely Long Display Name From The EDID".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · An Extremely Long Display N… (1/2)");
        s.displays[0].name = "Twenty-seven chars, then X Y Z".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Twenty-seven chars, then X… (1/2)");
        s.displays[0].name = "Écran 日本 — twenty-eight chrs".into();
        assert_eq!(s.displays[0].name.chars().count(), 28);
        assert_eq!(bar_label("mac", Some(&s)), "mac · Écran 日本 — twenty-eight chrs (1/2)", "28 chars: kept whole");
    }

    #[test]
    fn connection_bar_label_without_a_name() {
        // no EDID name: say which display it is, never "mac ·  (1/2)"
        let mut s = state(9, 0, &[1, 9]);
        for blank in ["", "   "] {
            s.displays[1].name = blank.into();
            assert_eq!(bar_label("mac", Some(&s)), "mac · Display 2 (2/2)", "{blank:?}");
        }
    }

    /// A display without an EDID name is "Display N" (its place in the list) everywhere: the
    /// Display menu, the change toasts and the connection bar share the fallback.
    #[test]
    fn unnamed_displays_are_named_by_position() {
        assert_eq!(display_name("DELL U2723QE", Some(3)), "DELL U2723QE");
        assert_eq!(display_name("  DELL  ", None), "DELL", "trimmed");
        assert_eq!(display_name(" \t ", Some(2)), "Display 2");
        assert_eq!(display_name("", None), "Unnamed display");
        assert_eq!(display_name("DELL\n\u{202e}2\u{1b}[2J", None), "DELL2[2J");
        let list = match_list();
        for blank in ["", "   "] {
            let mut d = by(&list, 1);
            d.name = blank.into();
            assert_eq!(label(&d, 2), "Display 2 — 1512×982 HiDPI @ 120 Hz · main", "{blank:?}");
            let mut s = state(9, 9, &[1, 9]);
            s.displays[1].name = blank.into();
            s.names.insert(9, blank.into());
            assert_eq!(s.name(9), "Display 2");
            assert_eq!(changed_toast(&s, 9, DISPLAY_REASON_SELECTED, 9, false), "Display: “Display 2” (2/2)");
            assert_eq!(changed_toast(&s, 9, DISPLAY_REASON_HOST, 9, false), "Display: “Display 2” (chosen on that computer)");
            assert_eq!(bar_label("mac", Some(&s)), "mac · Display 2 (2/2)");
            // gone from the list: its place is unknown, but the toast still has a name
            s.apply_list(1, 0, vec![by(&list, 1)]);
            assert_eq!(changed_toast(&s, 1, DISPLAY_REASON_FALLBACK, 9, false), "“Unnamed display” went away — showing “Built-in Retina Display”");
        }
    }

    #[test]
    fn connection_bar_label_keeps_combined_chars_whole() {
        let mut s = state(1, 0, &[1, 9]);
        // decomposed "é" (e + U+0301) straddling the 27-char cut: both go, not just the accent
        s.displays[0].name = "Twenty-six chars, then cafe\u{301} Display".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Twenty-six chars, then caf… (1/2)");
        // two marks on the last char kept: the base and both marks go together
        s.displays[0].name = "Twenty-seven chars, then e\u{301}\u{302} more".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Twenty-seven chars, then… (1/2)");
        // precomposed accents are single chars and just count as one
        s.displays[0].name = "Écran très très très très long".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Écran très très très très l… (1/2)");
        // a ZWJ emoji family (man ZWJ woman ZWJ girl) is dropped whole, not left as a fragment
        s.displays[0].name = "Display for the whole fam \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} etc".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Display for the whole fam… (1/2)");
        // the cut never lands right after a ZWJ (man at 25, ZWJ at 26, woman at the cut)
        s.displays[0].name = "abcdefghijklmnopqrstuvwxy\u{1F468}\u{200D}\u{1F469} tail".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · abcdefghijklmnopqrstuvwxy… (1/2)");
        // a skin-toned emoji keeps its modifier or loses both (the prefix is 25 chars)
        s.displays[0].name = "Twenty-six chars here, ok\u{1F44D}\u{1F3FD} tail".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Twenty-six chars here, ok\u{1F44D}\u{1F3FD}… (1/2)");
        s.displays[0].name = "Twenty-six chars here, ok!\u{1F44D}\u{1F3FD} tail".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Twenty-six chars here, ok!… (1/2)");
        // a flag (two regional indicators) is never halved
        s.displays[0].name = "Twenty-six chars here, ok \u{1F1EF}\u{1F1F5} tail".into();
        assert_eq!(bar_label("mac", Some(&s)), "mac · Twenty-six chars here, ok… (1/2)");
        // long runs of clusters: always cut between two of them
        for name in ["e\u{301}".repeat(40), "\u{1F44D}\u{1F3FD}".repeat(30), "\u{1F1EF}\u{1F1F5}".repeat(30)] {
            s.displays[0].name = name;
            let l = bar_label("mac", Some(&s));
            assert!(l.ends_with("… (1/2)"), "{l}");
            assert!(!l.contains("…\u{301}") && !l.contains("…\u{1F3FD}"), "{l}");
            assert!(!l.contains("e…") && !l.contains("\u{1F44D}…"), "base char kept without its mark: {l}");
            assert_eq!(l.chars().filter(|&c| is_regional(c)).count() % 2, 0, "half a flag: {l}");
        }
    }

    #[test]
    fn identity_serde_roundtrip() {
        let i = DisplayIdentity { id: 5, vendor: 0x10AC, model: 0x4268, serial: 7, name: "DELL".into() };
        let j = serde_json::to_string(&i).unwrap();
        assert_eq!(serde_json::from_str::<DisplayIdentity>(&j).unwrap(), i);
        assert_eq!(serde_json::from_str::<DisplayIdentity>(r#"{"name":"x"}"#).unwrap().vendor, 0, "missing fields default");
    }
}
