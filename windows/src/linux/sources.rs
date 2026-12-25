//! Which microphone Glide records from: the one the desktop has chosen, but never one that Glide itself made of
//! another computer's. Otherwise the voice of somebody who lends this computer a microphone could be passed on to a third
//! computer without their knowing.

use pipewire as pw;
use pw::registry::GlobalObject;
use pw::spa::utils::dict::DictRef;
use pw::types::ObjectType;
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

/// `node.name` of the microphone that Glide adds (host::linux::microphone).
pub const OWN: &str = "glide-microphone";

#[derive(Clone, Debug, Default)]
struct Source {
    name: String,
    /// `object.serial`: never used again for another one.
    serial: String,
    priority: i64,
    own: bool,
}

#[derive(Debug, Default)]
struct Sources {
    all: BTreeMap<u32, Source>,
    /// The name of the one the desktop has chosen.
    default: Option<String>,
}

impl Sources {
    fn add(&mut self, id: u32, get: impl Fn(&str) -> Option<String>) {
        if !get("media.class").is_some_and(|c| c.starts_with("Audio/Source") || c == "Audio/Duplex") {
            return;
        }
        let (Some(name), Some(serial)) = (get("node.name"), get("object.serial")) else { return };
        let own = name.starts_with(OWN) || get("application.name").as_deref() == Some("Glide");
        let priority = get("priority.session").and_then(|p| p.parse().ok()).unwrap_or(0);
        self.all.insert(id, Source { name, serial, priority, own });
    }

    /// The serial number of the one to record from.
    fn choice(&self) -> Option<String> {
        let others = || self.all.values().filter(|s| !s.own);
        let default = others().find(|s| Some(&s.name) == self.default.as_ref());
        default.or_else(|| others().max_by_key(|s| s.priority)).map(|s| s.serial.clone())
    }
}

/// The value of `default.audio.source`: `{"name":"…"}`.
fn name_in(value: Option<&str>) -> Option<String> {
    serde_json::from_str::<serde_json::Value>(value?).ok()?.get("name")?.as_str().map(String::from)
}

type Kept = (pw::metadata::Metadata, pw::metadata::MetadataListener);

/// Knows the microphones of this computer for as long as it lives. Its fields go in this order.
pub struct Watch {
    _heard: pw::registry::Listener,
    _done: pw::core::Listener,
    _metadata: Rc<RefCell<Option<Kept>>>,
    _registry: pw::registry::RegistryRc,
    sources: Rc<RefCell<Sources>>,
    ready: Rc<Cell<bool>>,
}

impl Watch {
    /// `changed` is called when there is something new to choose from.
    pub fn new(core: &pw::core::CoreRc, changed: impl Fn() + Clone + 'static) -> Result<Watch, pw::Error> {
        let registry = core.get_registry_rc()?;
        let (sources, ready) = (Rc::new(RefCell::new(Sources::default())), Rc::new(Cell::new(false)));
        let metadata: Rc<RefCell<Option<Kept>>> = Rc::default();
        // All there is has been named after one round trip, and what the desktop has chosen after a second.
        let _done = core
            .add_listener_local()
            .done({
                let (core, ready, changed, rounds) = (core.downgrade(), ready.clone(), changed.clone(), Cell::new(0));
                move |id, _| {
                    if id != pw::core::PW_ID_CORE || ready.get() {
                        return;
                    }
                    rounds.set(rounds.get() + 1);
                    match core.upgrade().filter(|_| rounds.get() < 2) {
                        Some(c) => drop(c.sync(0)),
                        None => {
                            ready.set(true);
                            changed();
                        }
                    }
                }
            })
            .register();
        let _heard = registry
            .add_listener_local()
            .global({
                let (registry, sources, metadata, changed) = (registry.downgrade(), sources.clone(), metadata.clone(), changed.clone());
                move |o: &GlobalObject<&DictRef>| {
                    let get = |k: &str| o.props.and_then(|p| p.get(k)).map(String::from);
                    match o.type_ {
                        ObjectType::Node => {
                            sources.borrow_mut().add(o.id, get);
                            changed();
                        }
                        ObjectType::Metadata if get("metadata.name").as_deref() == Some("default") => {
                            let Some(m) = registry.upgrade().and_then(|r| r.bind::<pw::metadata::Metadata, _>(o).ok()) else { return };
                            let (sources, changed) = (sources.clone(), changed.clone());
                            let heard = m
                                .add_listener_local()
                                .property(move |_, key, _, value| {
                                    // No key: all are gone.
                                    if key.is_none_or(|k| k == "default.audio.source") {
                                        sources.borrow_mut().default = name_in(value);
                                        changed();
                                    }
                                    0
                                })
                                .register();
                            *metadata.borrow_mut() = Some((m, heard));
                        }
                        _ => {}
                    }
                }
            })
            .global_remove({
                let sources = sources.clone();
                move |id| {
                    if sources.borrow_mut().all.remove(&id).is_some() {
                        changed();
                    }
                }
            })
            .register();
        core.sync(0)?;
        Ok(Watch { _heard, _done, _metadata: metadata, _registry: registry, sources, ready })
    }

    /// It knows all of them.
    pub fn ready(&self) -> bool {
        self.ready.get()
    }

    pub fn choice(&self) -> Option<String> {
        self.sources.borrow().choice()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_what_glide_made() {
        let mut s = Sources::default();
        let mut add = |id: u32, class: &str, name: &str, app: &str, priority: &str| {
            let of = [("media.class", class.to_string()), ("node.name", name.into()), ("object.serial", format!("{}", id + 100)), ("application.name", app.into()), ("priority.session", priority.into())];
            s.add(id, |k| of.iter().find(|(n, v)| *n == k && !v.is_empty()).map(|(_, v)| v.clone()));
        };
        add(1, "Audio/Sink", "speakers", "", "1000");
        add(2, "Audio/Source", OWN, "Glide", "3000");
        add(3, "Audio/Source", "glide-microphone.2", "", "3000");
        add(4, "Audio/Source/Virtual", "renamed", "Glide", "3000");
        s.default = name_in(Some(r#"{"name":"glide-microphone"}"#));
        assert_eq!(s.choice(), None, "there is no other");
        let mut add = |id: u32, name: &str, priority: &str| {
            let of = [("media.class", "Audio/Source"), ("node.name", name), ("object.serial", if id == 5 { "105" } else { "106" }), ("priority.session", priority)];
            s.add(id, |k| of.iter().find(|(n, _)| *n == k).map(|(_, v)| v.to_string()));
        };
        add(5, "webcam", "1800");
        add(6, "headset", "2000");
        assert_eq!(s.choice().as_deref(), Some("106"), "the best of the others");
        s.default = name_in(Some(r#"{"name":"webcam"}"#));
        assert_eq!(s.choice().as_deref(), Some("105"), "what the desktop has chosen");
        s.default = name_in(Some("webcam"));
        assert_eq!(s.choice().as_deref(), Some("106"));
        assert_eq!(name_in(None), None);
    }
}
