//! The menu below the bar: the one the Windows viewer has (`crate::menu_model`), without what this
//! viewer can't do yet.

use super::pane::{Content, Pane};
use super::window::Event;
use crate::menu_model::{build, Cmd, Item, MenuState};
use crate::ui::menu::{Choice, Menu};
use crate::ui::session::Picture;
use std::time::{Duration, Instant};

/// Whether the Linux viewer can do it. `card`: a graphics card decodes; the processor is given
/// pictures of one size only.
fn offered(c: Cmd, card: bool) -> bool {
    use Cmd as C;
    match c {
        C::ResolutionWindow | C::Resolution2560 | C::Resolution1920 => card,
        C::Bitrate(_) => true,
        C::DisplayAutomatic | C::DisplayCrisp | C::DisplayRetina | C::DisplaySmooth | C::DisplayManual => true,
        C::SendSpotlight | C::SendMissionControl | C::SendAppSwitcher | C::SendForceQuit | C::SendLockScreen | C::SendScreenshot => true,
        C::ShowDefaultDisplay | C::ShowDisplay(_) | C::NextDisplay | C::PrevDisplay | C::ShowAllDisplays => true,
        C::ToggleMute | C::ToggleMicrophone | C::ToggleClipboard | C::TypeClipboard | C::ToggleFullscreen | C::ToggleKeyboard | C::ToggleCtrlAsCmd | C::ToggleNaturalScroll => true,
        C::PinBar | C::ToggleHud | C::RefreshPicture | C::UpdateHost | C::Reconnect | C::Disconnect | C::Connect => true,
        C::ModeFast | C::ModeHybrid | C::ModeSharp | C::LatencyTest | C::ToggleRelativeMouse => false,
        C::Settings | C::Connections => true,
        C::SetUp | C::OpenMenu => false,
        C::SendFiles | C::ReceiveFiles | C::CancelFiles | C::OpenReceived => true,
        // Files and folders are copied the same way.
        C::SendFolder => false,
        C::PowerLock | C::PowerSleep | C::PowerSignOut | C::PowerRestart | C::PowerShutDown | C::TogglePrivacy => true,
        C::ToggleSecurityKeys | C::UsbDevice(_) | C::UsbInstall | C::UsbRepair | C::UsbStopSharing => false,
    }
}

/// `items` without the others, and without the headings and lines that then belong to nothing.
fn only(items: Vec<Item>, card: bool) -> Vec<Item> {
    let mut out: Vec<Item> = Vec::new();
    // Something was left out since the last heading or line.
    let mut left_out = false;
    for i in items {
        let i = match i {
            Item::Cmd { cmd, .. } if !offered(cmd, card) => {
                left_out = true;
                continue;
            }
            Item::Sub { label, enabled, items } => {
                let items = only(items, card);
                if !items.iter().any(|i| matches!(i, Item::Cmd { .. } | Item::Sub { .. } | Item::Info(_))) {
                    left_out = true;
                    continue;
                }
                Item::Sub { label, enabled, items }
            }
            // Instead of a file dialog.
            Item::Cmd { cmd: Cmd::SendFiles, label, checked, radio, enabled } => {
                Item::Cmd { cmd: Cmd::SendFiles, label: label.replace("files to", "files copied here to").replace('…', ""), checked, radio, enabled }
            }
            i => i,
        };
        if matches!(i, Item::Separator | Item::Info(_)) {
            if std::mem::take(&mut left_out) && matches!(out.last(), Some(Item::Info(_))) {
                out.pop();
            }
            if i == Item::Separator && matches!(out.last(), None | Some(Item::Separator)) {
                continue;
            }
        }
        out.push(i);
    }
    if left_out && matches!(out.last(), Some(Item::Info(_))) {
        out.pop();
    }
    while out.last() == Some(&Item::Separator) {
        out.pop();
    }
    out
}

pub fn items(s: &MenuState, card: bool) -> Vec<Item> {
    only(build(s), card)
}

struct Open {
    items: Vec<Item>,
    menu: Menu<Cmd>,
    choice: Option<Choice<Cmd>>,
}

impl Content for Open {
    fn size(&self) -> (f32, f32) {
        self.menu.size().into()
    }
    fn ui(&mut self, ui: &mut egui::Ui) {
        self.choice = self.choice.take().or(self.menu.ui(ui));
    }
}

/// It is on the screen.
pub struct OpenMenu {
    open: Open,
    pane: Pane,
}

impl OpenMenu {
    /// `keyboard`: opened with it.
    pub fn new(items: Vec<Item>, keyboard: bool, now: Instant) -> OpenMenu {
        OpenMenu { open: Open { menu: Menu::floating(items.clone(), keyboard), items, choice: None }, pane: Pane::new(now) }
    }

    /// The connection was lost or made, or something else changed what it offers.
    pub fn renew(&mut self, items: Vec<Item>, now: Instant) {
        if self.open.items != items {
            self.open.menu.renew(items.clone());
            self.open.items = items;
            self.pane.due = Some(now);
        }
    }

    pub fn on_event(&mut self, e: Event, corner: (i32, i32), now: Instant) {
        self.pane.on_event(e, corner, now);
    }

    pub fn due_in(&self, now: Instant) -> Option<Duration> {
        self.pane.due_in(now)
    }

    /// Its picture if it changed, and what was chosen.
    pub fn look(&mut self, room: (i32, i32), scale: u32, now: Instant) -> (Option<Picture>, Option<Choice<Cmd>>) {
        if self.open.menu.within(room.0 as f32) {
            self.pane.due = Some(now);
        }
        (self.pane.draw(&mut self.open, room, scale, true, now), self.open.choice)
    }
}

#[cfg(test)]
mod tests {
    use super::super::keys::Key;
    use super::*;
    use crate::menu_model::{to_text, DisplayInfo};
    use crate::protocol::HostType;

    fn state() -> MenuState {
        MenuState {
            host_name: "Studio Mac".into(),
            host_type: Some(HostType::Mac),
            connected: true,
            display: Some(DisplayInfo { preference: 0, mode_w: 2560, mode_h: 1440, hidpi: true }),
            audio_muted: Some(false),
            clipboard_on: true,
            ..MenuState::default()
        }
    }

    #[test]
    fn what_it_offers() {
        let all = to_text(&items(&state(), true));
        for has in ["Connected to Studio Mac", "Picture", "Stream resolution", "Match window", "Refresh picture", "Mac display mode", "Spotlight", "Ctrl as Command", "Clipboard sync", "Pin connection bar", "Stats overlay", "Disconnect", "Settings…", "Computers…"] {
            assert!(all.contains(has), "{has} is missing:\n{all}");
        }
        for not in ["Stream mode", "4:4:4", "Files", "USB", "Relative"] {
            assert!(!all.contains(not), "{not}:\n{all}");
        }
        let files = to_text(&items(&MenuState { files_on: true, file_transfer: true, file_pull: true, ..state() }, true));
        for has in ["Send files copied here to the Mac\n", "Receive files copied on the Mac", "Cancel file transfer", "Open received files folder"] {
            assert!(files.contains(has), "{has} is missing:\n{files}");
        }
        assert!(!files.contains("older to"), "{files}");
        let slow = to_text(&items(&state(), false));
        assert!(slow.contains("Video bitrate per display") && slow.contains("Low latency (6 Mbps)"), "{slow}");
        assert!(!slow.contains("Stream resolution") && slow.contains("Refresh picture"), "{slow}");
        let pc = to_text(&items(&MenuState { host_type: Some(HostType::Windows), ..state() }, true));
        assert!(!pc.contains("Mac") || pc.matches("Mac").count() == 1, "only the name:\n{pc}");
    }

    /// No heading without anything below it, and no line at an end or beside another one.
    #[test]
    fn nothing_is_left_over() {
        fn check(items: &[Item]) {
            assert!(!items.is_empty() && items[0] != Item::Separator && items.last() != Some(&Item::Separator), "{items:?}");
            assert!(!items.windows(2).any(|w| w[0] == Item::Separator && w[1] == Item::Separator), "{items:?}");
            for i in items {
                if let Item::Sub { items, .. } = i {
                    check(items);
                }
            }
        }
        for connected in [true, false] {
            for card in [true, false] {
                for host_type in [None, Some(HostType::Mac), Some(HostType::Linux)] {
                    check(&items(&MenuState { connected, host_type, paused: !connected, ..state() }, card));
                }
            }
        }
    }

    /// It follows the connection while it is open, in the submenu it is in.
    #[test]
    fn it_follows_the_connection() {
        let now = Instant::now();
        let off = MenuState { connected: false, ..state() };
        let mut m = OpenMenu::new(items(&off, true), true, now);
        let press = |m: &mut OpenMenu, sym: u32| {
            for down in [true, false] {
                m.on_event(Event::Key(Key { code: 0, sym, repeats: true }, down), (0, 0), now);
            }
            m.look((1280, 700), 120, now).1
        };
        assert_eq!(press(&mut m, 0x79), None, "y opens “Mac display mode”");
        assert_eq!(press(&mut m, 0x63), None, "nothing to choose there without a connection");
        m.renew(items(&off, true), now);
        assert!(m.look((1280, 700), 120, now).0.is_none(), "as before");
        m.renew(items(&state(), true), now);
        assert!(m.look((1280, 700), 120, now).0.is_some());
        assert_eq!(press(&mut m, 0x63), Some(Choice::Command(Cmd::DisplayCrisp)));
        // Its submenu is gone: back to the beginning.
        let mut m = OpenMenu::new(items(&state(), true), true, now);
        assert_eq!(press(&mut m, 0x79), None);
        m.renew(items(&MenuState { host_type: Some(HostType::Linux), ..state() }, true), now);
        assert_eq!(press(&mut m, 0x75), Some(Choice::Command(Cmd::ToggleMute)));
    }

    #[test]
    fn the_keyboard_chooses() {
        let mut now = Instant::now();
        let mut m = OpenMenu::new(items(&state(), true), true, now);
        let mut press = |sym: u32| {
            for down in [true, false] {
                m.on_event(Event::Key(Key { code: 0, sym, repeats: true }, down), (0, 0), now);
            }
            now += Duration::from_millis(50);
            m.look((1280, 700), 120, now).1
        };
        assert_eq!(press(0x75), Some(Choice::Command(Cmd::ToggleMute)), "u is marked in “Mute audio”");
        let mut m = OpenMenu::new(items(&state(), true), true, now);
        let (p, none) = m.look((1280, 700), 120, now);
        let p = p.unwrap();
        assert!(none.is_none() && p.w >= 232 && p.h > 300 && p.pixels[0] == 0, "round corners: {}x{}", p.w, p.h);
        // A narrow window: it is no wider.
        let narrow = m.look((250, 700), 120, now).0.unwrap();
        assert!(narrow.w == 250 && p.w > 250 && m.open.menu.size().x == 250.0, "{} of {}", narrow.w, p.w);
        assert!(m.look((250, 700), 120, now).0.is_none(), "as before");
        m.on_event(Event::Key(Key { code: 0, sym: 0xFF1B, repeats: false }, true), (0, 0), now);
        assert_eq!(m.look((1280, 700), 120, now).1, Some(Choice::Nothing));
    }
}
