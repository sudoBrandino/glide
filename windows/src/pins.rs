//! Which keys this viewer trusts, all in one place (docs/PROTOCOL.md §2.3). A pin is kept under an address, but it
//! stands for the computer: a computer that proves a key pinned under any address is a known one, and is forgotten
//! under all of them at once. Only a computer in the list is known: nobody could unpair another one. Mirrors GlideCore `Pins`.

use crate::config::{Config, PinnedHost};
use crate::connections::SavedConnection;
use std::collections::HashSet;

pub type Key = [u8; 32];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The key pinned for this address.
    Paired,
    /// No key is pinned for this address, and this one is pinned under another.
    Known,
    /// Only with the code on both screens.
    Pair,
    /// Another key than the pinned one. Nothing more is sent.
    Refused,
}

/// What to do with the key that a computer has just proved. `pinned`: the one for this address. `known`:
/// `Config::known_keys`. `pair_asked`: the computer itself wants to pair again.
pub fn judge(proved: &Key, pinned: Option<&Key>, known: &HashSet<Key>, pair_asked: bool) -> Verdict {
    match pinned {
        Some(p) if p != proved => Verdict::Refused,
        _ if pair_asked => Verdict::Pair,
        Some(_) => Verdict::Paired,
        None if known.contains(proved) => Verdict::Known,
        None => Verdict::Pair,
    }
}

/// A new address turned out to be a computer that is paired already.
pub fn known_line(name: &str) -> String {
    if name.is_empty() { "This computer is already paired.".into() } else { format!("This is {name}, already paired.") }
}

impl Config {
    /// Every key pinned by this viewer.
    pub fn paired_keys(&self) -> HashSet<Key> {
        self.pinned_hosts.values().filter_map(PinnedHost::key_bytes).collect()
    }

    /// The keys that need no pairing at `target`, if nothing is pinned there: those of the computers in the list, and the
    /// one that the entry for `target` led to before its address was changed. A key without an entry (one that an older
    /// version left behind, or of a computer that was never saved) counts at its own address only.
    pub fn known_keys(&self, target: &str) -> HashSet<Key> {
        let at = |s: &SavedConnection| s.pin_key(self.listen_port);
        let moved = self.connections.iter().filter(|s| at(s) == target).filter_map(|s| self.pinned_key(s.moved_from.as_deref()?));
        self.connections.iter().filter_map(|s| self.pinned_key(&at(s))).chain(moved).collect()
    }

    /// The `pinned_hosts` entries of the computer pinned for `target`, that one included.
    pub fn places(&self, target: &str) -> Vec<String> {
        self.pinned_key(target).map(|k| self.places_of(&k)).unwrap_or_default()
    }

    fn places_of(&self, key: &Key) -> Vec<String> {
        self.pinned_hosts.iter().filter(|(_, p)| p.key_bytes().as_ref() == Some(key)).map(|(k, _)| k.clone()).collect()
    }

    /// The other addresses under which the computer of `target` is known, each with the port it answered on.
    pub fn other_addresses(&self, target: &str, fallback: Option<&str>) -> Vec<String> {
        let Some(key) = self.pinned_key_or(target, fallback) else { return Vec::new() };
        // `listen:PORT`: there it was the computer that connected.
        let dialed = |k: String| match (self.pinned_hosts[&k].port, k.rsplit_once(':')) {
            (Some(port), Some((host, _))) => format!("{host}:{port}"),
            _ => k,
        };
        self.places_of(&key).into_iter().filter(|k| k != target && !k.starts_with("listen:")).map(dialed).collect()
    }

    /// `target` proved `key`, which is pinned under another address: from now on it is pinned here as well, with all
    /// that is known about the computer. `port`: the one it answered on. Returns its name; None = the key isn't pinned, and nothing changes.
    pub fn recognize(&mut self, target: &str, key: &Key, port: Option<u16>) -> Option<String> {
        if self.pinned_key(target).is_some() {
            return None;
        }
        // The one it was paired under first.
        let all = self.places_of(key);
        let from = all.iter().min_by(|a, b| self.pinned_hosts[*a].paired.cmp(&self.pinned_hosts[*b].paired))?.clone();
        let pin = PinnedHost { found_at: None, port, ..self.pinned_hosts[&from].clone() };
        let is_it = |s: &&SavedConnection| all.contains(&s.pin_key(self.listen_port)) || s.moved_from.as_ref().is_some_and(|m| all.contains(m));
        let name = self.connections.iter().find(is_it).map_or_else(|| pin.name.clone(), |s| s.name.clone());
        self.pinned_hosts.insert(target.into(), pin);
        if let Some(w) = self.wake.get(&from).cloned() {
            self.wake.insert(target.into(), w);
        }
        if let Some(d) = self.last_display.get(&from).cloned() {
            self.last_display.entry(target.into()).or_insert(d);
        }
        if let Some(on) = self.all_displays.get(&from).copied() {
            self.all_displays.entry(target.into()).or_insert(on);
        }
        self.settle();
        Some(name)
    }

    /// Forgets the computer pinned for `target`: its key under every address, and what was kept with it. Returns the
    /// pin there was for `target`.
    pub fn forget(&mut self, target: &str) -> Option<PinnedHost> {
        let pin = self.pinned_hosts.get(target).cloned();
        if let Some(key) = self.pinned_key(target) {
            self.forget_key(&key);
        }
        self.forget_place(target);
        pin
    }

    pub fn forget_key(&mut self, key: &Key) {
        for k in self.places_of(key) {
            self.forget_place(&k);
        }
    }

    /// `target` isn't in the list any more. Its computer is forgotten if no other entry is the same one, else only
    /// this address of it. Returns whether the computer was forgotten.
    pub fn forget_unused(&mut self, target: &str) -> bool {
        if self.connections.iter().any(|s| s.pin_key(self.listen_port) == target) {
            return false;
        }
        if self.is_used(target, None) {
            self.forget_place(target);
            return false;
        }
        self.forget(target).is_some()
    }

    /// Is there an entry in the list, other than `except` (its id), for the computer of `target`?
    pub fn is_used(&self, target: &str, except: Option<&str>) -> bool {
        let places = self.places(target);
        self.connections.iter().filter(|s| Some(s.id.as_str()) != except).map(|s| s.pin_key(self.listen_port)).any(|k| k == target || places.contains(&k))
    }

    /// The entry `id` has got another address than `old` (a pin's name): the computer it led to stays known there until
    /// one has answered.
    pub fn moved(&mut self, id: &str, old: String) {
        let (paired, port) = (self.pinned_key(&old).is_some(), self.listen_port);
        if let Some(s) = self.connections.iter_mut().find(|s| s.id == id && paired && s.pin_key(port) != old) {
            s.moved_from = Some(old);
        }
        self.settle();
    }

    /// An entry whose address was changed leads to a paired computer again. If that is another one than before, the one
    /// from before is forgotten, unless another entry is that computer. `Store` does this with every change.
    pub fn settle(&mut self) {
        for i in 0..self.connections.len() {
            let s = &self.connections[i];
            let (Some(from), Some(key)) = (s.moved_from.clone(), self.pinned_key(&s.pin_key(self.listen_port))) else { continue };
            self.connections[i].moved_from = None;
            if self.pinned_key(&from) != Some(key) {
                self.forget_unused(&from);
            }
        }
    }

    /// The pins after this process changed them from `before` to `after`, on top of those in the file by now
    /// (`self`, see `connections::merge`). Only a new pairing pairs: what a session noticed about its computer, also
    /// that it is known at another address, doesn't bring it back when it was unpaired meanwhile, and doesn't
    /// replace a newer pairing.
    pub fn merge_pins(&mut self, before: &Config, after: &Config) {
        fn pairing(p: &PinnedHost) -> (&str, &str) {
            (&p.key, &p.paired)
        }
        let had: HashSet<_> = before.pinned_hosts.values().map(pairing).collect();
        let paired = self.paired_keys();
        self.pinned_hosts.retain(|t, _| after.pinned_hosts.contains_key(t) || !before.pinned_hosts.contains_key(t));
        for (target, a) in &after.pinned_hosts {
            match before.pinned_hosts.get(target) {
                Some(b) if a == b => {}
                Some(b) if pairing(a) == pairing(b) => {
                    if let Some(p) = self.pinned_hosts.get_mut(target).filter(|p| p.key == a.key) {
                        // All of them, so that a new one isn't forgotten here.
                        let PinnedHost { key: _, paired: _, name, away, network_names, found_at, port, system } = a.clone();
                        macro_rules! changed {
                            ($($f:ident),+) => { $(if b.$f != $f { p.$f = $f; })+ };
                        }
                        changed!(name, away, network_names, found_at, port, system);
                    }
                }
                // Unpaired meanwhile.
                _ if had.contains(&pairing(a)) && !a.key_bytes().is_some_and(|k| paired.contains(&k)) => {}
                _ => _ = self.pinned_hosts.insert(target.clone(), a.clone()),
            }
        }
        // They go with the pairing.
        self.wake.retain(|target, _| self.pinned_hosts.contains_key(target));
    }

    fn forget_place(&mut self, target: &str) {
        for s in self.connections.iter_mut().filter(|s| s.moved_from.as_deref() == Some(target)) {
            s.moved_from = None;
        }
        self.pinned_hosts.remove(target);
        self.wake.remove(target);
        self.last_display.remove(target);
        self.all_displays.remove(target);
    }

    /// Another saved entry for the computer of `s`: the list offers to keep only one.
    pub fn twin(&self, s: &SavedConnection) -> Option<&SavedConnection> {
        // One that waits for the computer to connect isn't a way to it.
        let dials = |s: &SavedConnection| s.is_supported() && !s.address.trim().is_empty();
        let key = self.pinned_key(&s.pin_key(self.listen_port)).filter(|_| dials(s))?;
        self.connections.iter().find(|o| o.id != s.id && dials(o) && self.pinned_key(&o.pin_key(self.listen_port)) == Some(key))
    }

    /// Takes the entry `id` out of the list and keeps its address as another way to the same computer. Returns the id
    /// of the one that stays; None = it has no twin, and nothing changes.
    pub fn combine(&mut self, id: &str) -> Option<String> {
        let gone = self.connections.iter().find(|s| s.id == id)?.clone();
        let stays = self.twin(&gone)?.id.clone();
        let s = self.connections.iter_mut().find(|s| s.id == stays)?;
        s.favorite |= gone.favorite;
        // Both in UTC.
        s.last_connected = s.last_connected.take().max(gone.last_connected);
        self.connections.retain(|s| s.id != id);
        if self.active_connection.as_deref() == Some(id) {
            self.active_connection = None;
            let _ = crate::connections::activate(self, &stays);
        }
        Some(stays)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: Key = [7; 32];

    fn pinned(at: &[(&str, Key, &str)]) -> Config {
        let mut c = Config::default();
        for (target, key, paired) in at {
            c.pinned_hosts.insert(target.to_string(), PinnedHost { key: crate::util::hex(key), name: "Studio".into(), paired: paired.to_string(), ..Default::default() });
        }
        c
    }

    fn entry(id: &str, name: &str, address: &str) -> SavedConnection {
        SavedConnection { id: id.into(), name: name.into(), address: address.into(), accept_incoming: false, ..Default::default() }
    }

    #[test]
    fn only_a_pinned_key_gets_in_without_the_code() {
        let known = HashSet::from([K, [8; 32]]);
        assert_eq!(judge(&K, Some(&K), &known, false), Verdict::Paired);
        assert_eq!(judge(&K, None, &known, false), Verdict::Known);
        assert_eq!(judge(&[9; 32], None, &known, false), Verdict::Pair);
        // Another known computer at an address that belongs to one: still a warning.
        assert_eq!(judge(&[8; 32], Some(&K), &known, false), Verdict::Refused);
        assert_eq!(judge(&[8; 32], Some(&K), &known, true), Verdict::Refused);
        assert_eq!(judge(&K, Some(&K), &known, true), Verdict::Pair);
        assert_eq!(judge(&K, None, &known, true), Verdict::Pair);
    }

    #[test]
    fn a_known_computer_is_pinned_at_its_new_address_too() {
        let mut c = pinned(&[("10.0.0.5:7420", K, "2026-02-01T00:00:00Z"), ("listen:7420", K, "2026-03-01T00:00:00Z")]);
        c.pinned_hosts.get_mut("10.0.0.5:7420").unwrap().found_at = Some("10.0.0.6:7420".into());
        c.wake.insert("10.0.0.5:7420".into(), vec![serde_json::json!({"mac": "02:00:00:00:00:01"})]);
        c.connections = vec![entry("a", "My Mac", "10.0.0.5")];
        assert_eq!(c.recognize("10.8.0.5:7420", &[9; 32], None), None);
        assert_eq!(c.pinned_hosts.len(), 2);
        assert_eq!(c.recognize("10.8.0.5:7420", &K, Some(7421)).as_deref(), Some("My Mac"));
        assert_eq!(c.pinned_key("10.8.0.5:7420"), Some(K));
        assert_eq!(c.pinned_hosts["10.8.0.5:7420"].found_at, None);
        assert_eq!(c.wake["10.8.0.5:7420"], c.wake["10.0.0.5:7420"]);
        assert_eq!(c.other_addresses("10.8.0.5:7420", None), ["10.0.0.5:7420"]);
        assert_eq!(c.other_addresses("10.0.0.5:7420", None), ["10.8.0.5:7421"], "each on its own port");
        assert_eq!(c.recognize("10.8.0.5:7420", &K, None), None, "it is pinned there now");
    }

    /// What a computer with `key` gets at `target`.
    fn verdict(key: &Key, target: &str, c: &Config) -> Verdict {
        judge(key, c.pinned_key(target).as_ref(), &c.known_keys(target), false)
    }

    /// The entry of a paired computer gets the address 10.0.0.6. What the file keeps.
    fn moved() -> Config {
        let mut c = pinned(&[("10.0.0.5:7420", K, "2026-02-01T00:00:00Z")]);
        c.connections = vec![entry("a", "Studio", "10.0.0.5")];
        readdress(&mut c, "a", "10.0.0.6");
        crate::config::parse(&crate::config::to_json(&c)).config
    }

    fn readdress(c: &mut Config, id: &str, address: &str) {
        let draft = crate::connections::Draft { address: address.into(), ..crate::connections::Draft::from_saved(crate::connections::get(c, id).unwrap()) };
        crate::connections::update(c, id, &draft).unwrap();
    }

    const OTHER: Key = [9; 32];

    /// As `Store::pin_host`.
    fn pair(c: &mut Config, target: &str, key: &Key) {
        c.pinned_hosts.insert(target.into(), PinnedHost { key: crate::util::hex(key), ..Default::default() });
        c.settle();
    }

    #[test]
    fn an_entry_that_leads_to_another_computer_forgets_the_first() {
        let mut c = moved();
        assert_eq!(verdict(&OTHER, "10.0.0.6:7420", &c), Verdict::Pair);
        assert_eq!(verdict(&K, "10.0.0.77:7420", &c), Verdict::Pair, "only where the entry leads now");
        pair(&mut c, "10.0.0.6:7420", &OTHER);
        assert_eq!(c.paired_keys(), HashSet::from([OTHER]), "nobody could unpair the first one any more");
        assert_eq!(verdict(&K, "10.0.0.77:7420", &c), Verdict::Pair);
        assert_eq!(verdict(&K, "10.0.0.5:7420", &c), Verdict::Pair);
        assert_eq!(verdict(&OTHER, "10.0.0.77:7420", &c), Verdict::Known);
        assert_eq!(c.connections[0].moved_from, None);

        // Another entry is the first computer: it stays.
        let mut c = pinned(&[("10.0.0.5:7420", K, ""), ("10.8.0.5:7420", K, "")]);
        c.connections = vec![entry("a", "Studio", "10.0.0.5"), entry("b", "Studio VPN", "10.8.0.5")];
        readdress(&mut c, "b", "10.8.0.6");
        pair(&mut c, "10.8.0.6:7420", &OTHER);
        assert_eq!(verdict(&K, "10.0.0.77:7420", &c), Verdict::Known);
        assert_eq!(c.pinned_key("10.8.0.5:7420"), None, "that address was the changed entry's");
    }

    #[test]
    fn an_entry_that_leads_to_the_same_computer_at_its_new_address_needs_no_code() {
        let mut c = moved();
        assert_eq!(verdict(&K, "10.0.0.6:7420", &c), Verdict::Known);
        assert_eq!(c.recognize("10.0.0.6:7420", &K, None).as_deref(), Some("Studio"));
        assert_eq!(c.connections[0].moved_from, None);
        assert_eq!(c.other_addresses("10.0.0.6:7420", None), ["10.0.0.5:7420"]);

        // Twice, and back, before anything answered.
        let mut c = moved();
        readdress(&mut c, "a", "10.0.0.7");
        assert_eq!(verdict(&K, "10.0.0.7:7420", &c), Verdict::Known);
        readdress(&mut c, "a", "10.0.0.5");
        assert_eq!((c.connections[0].moved_from.as_deref(), verdict(&K, "10.0.0.5:7420", &c)), (None, Verdict::Paired));

        // Removed meanwhile.
        let mut c = moved();
        assert!(crate::connections::remove(&mut c, "a").unwrap().unpaired);
        assert!(c.pinned_hosts.is_empty());
    }

    /// Older versions left the key behind when an entry's address was changed.
    #[test]
    fn a_key_without_an_entry_counts_at_its_address_only() {
        let c = pinned(&[("10.0.0.5:7420", K, "")]);
        assert_eq!(verdict(&K, "10.0.0.5:7420", &c), Verdict::Paired);
        assert_eq!(verdict(&K, "10.0.0.6:7420", &c), Verdict::Pair);
    }

    #[test]
    fn forgetting_is_for_every_address() {
        let at = [("10.0.0.5:7420", K, ""), ("10.8.0.5:7420", K, ""), ("listen:7420", K, ""), ("10.0.0.9:7420", [8; 32], "")];
        let mut c = pinned(&at);
        assert_eq!(c.forget("10.8.0.5:7420").unwrap().key_bytes(), Some(K));
        assert_eq!(c.pinned_hosts.keys().collect::<Vec<_>>(), ["10.0.0.9:7420"]);
        assert!(c.forget("10.8.0.5:7420").is_none());

        // Out of the list: the computer stays while another entry is the same one.
        let mut c = pinned(&at);
        c.connections = vec![entry("a", "Studio", "10.0.0.5")];
        assert!(!c.forget_unused("10.8.0.5:7420"));
        assert_eq!(c.pinned_hosts.len(), 3);
        c.connections.clear();
        assert!(c.forget_unused("10.0.0.5:7420"));
        assert_eq!(c.pinned_hosts.len(), 1);
    }

    #[test]
    fn two_entries_for_one_computer_become_one() {
        let mut c = pinned(&[("10.0.0.5:7420", K, ""), ("10.8.0.5:7420", K, ""), ("10.0.0.9:7420", [8; 32], ""), ("listen:7420", K, "")]);
        c.connections = vec![entry("a", "Studio", "10.0.0.5"), entry("b", "Studio VPN", "10.8.0.5"), entry("c", "Other", "10.0.0.9"), entry("d", "Waits", "")];
        c.connections[1].favorite = true;
        c.connections[1].last_connected = Some("2026-02-01T00:00:00Z".into());
        assert_eq!(c.twin(&c.connections[0]).unwrap().id, "b");
        assert!(c.twin(&c.connections[2]).is_none() && c.twin(&c.connections[3]).is_none());
        crate::connections::activate(&mut c, "b").unwrap();
        assert_eq!(c.combine("c"), None);
        assert_eq!(c.combine("b").as_deref(), Some("a"));
        assert_eq!((c.active_connection.as_deref(), c.host.as_deref()), (Some("a"), Some("10.0.0.5")));
        assert!(c.connections[0].favorite && c.connections[0].last_connected.is_some());
        assert_eq!(c.other_addresses("10.0.0.5:7420", None), ["10.8.0.5:7420"], "still a way to it");
        assert_eq!(c.combine("a"), None);
    }
}
