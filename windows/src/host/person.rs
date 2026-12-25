//! What the person at this computer decides and sees about others who look through its files (docs/PROTOCOL.md §15.5).

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

/// Who looks through the files here, on one connection.
#[derive(Debug, Clone, PartialEq)]
pub struct Visitor {
    /// The connection's number.
    pub id: u64,
    pub key: [u8; 32],
    /// The name saved when it was paired.
    pub name: String,
}

/// Behind the file window of every session.
pub trait Person: Send + Sync {
    /// Paired computers may look through the folders here, as the switch is now.
    fn allows_files(&self) -> bool {
        true
    }
    /// `who` looks through the folders here beside the screen, for the first time in its session. May take a while.
    fn looked(&self, _who: &Visitor) {}
    /// A connection that is only for files is open until the answer is dropped. `lost` says then whether it got lost,
    /// and wasn't closed on purpose.
    fn files_open(&self, _who: &Visitor, _lost: Arc<AtomicBool>) -> Box<dyn Send> {
        Box::new(())
    }
    /// Files of `who` arrived in the folder `dir` and stay, whether or not their transfer was finished.
    fn got_files(&self, _who: &Visitor, _files: u32, _dir: &Path) {}
}

/// Says yes and wants to know nothing.
#[cfg(test)]
pub struct Nobody;

#[cfg(test)]
impl Person for Nobody {}

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
pub use here::{looked_at, looks, Here};

#[cfg_attr(not(any(windows, target_os = "linux")), allow(dead_code))]
mod here {
    use super::{Person, Visitor};
    use crate::files::count_files;
    use crate::host::auth::HostCtx;
    use crate::host::files::folders_on;
    use crate::host::stream::SessionSlot;
    use crate::host::trust::display_name;
    use crate::ipc::NoticeButton;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Shows the person a notification: title, text, and a button for it. Where that isn't possible, the sign has to do.
    type TellFn = Arc<dyn Fn(&str, &str, Option<NoticeButton>) + Send + Sync>;
    /// Shows that `who` has the files open, with a way to end that, until the answer is dropped. `again`: the person
    /// saw it a moment ago, so it draws no attention.
    type SignFn = Box<dyn Fn(&Visitor, bool) -> Box<dyn Send> + Send + Sync>;

    /// A viewer whose connection got lost is the same visit for this long.
    const SAME_VISIT: Duration = Duration::from_secs(5 * 60);
    /// Transfers that follow each other so soon are told together, but nobody waits longer than `TOLD_AFTER` for that.
    const TOGETHER: Duration = Duration::from_secs(4);
    const TOLD_AFTER: Duration = Duration::from_secs(60);
    /// Each computer is told about at most `OFTEN` times in `WITHIN`, visits and files each. Then once for all others.
    const OFTEN: usize = 3;
    const WITHIN: Duration = Duration::from_secs(5 * 60);

    /// When something of one viewer was told, and how many visits weren't.
    #[derive(Default)]
    struct Told {
        looks: Vec<Instant>,
        files: Vec<Instant>,
        more: u32,
    }

    struct Arrived {
        name: String,
        files: u32,
        dirs: Vec<PathBuf>,
        first: Instant,
        last: Instant,
    }

    pub struct Here {
        ctx: Arc<HostCtx>,
        slot: Arc<SessionSlot>,
        tell: TellFn,
        sign: SignFn,
        /// When the connection of these viewers got lost.
        lost: Arc<Mutex<HashMap<[u8; 32], Instant>>>,
        arrived: Arc<Mutex<HashMap<[u8; 32], Arrived>>>,
        told: Arc<Mutex<HashMap<[u8; 32], Told>>>,
        together: Duration,
        within: Duration,
    }

    /// Where the switch is.
    const SWITCH: &str = if cfg!(windows) { "You can turn this off in Glide under Settings, This computer." } else { "You can turn this off with: glide host files off" };

    pub fn looks(name: &str) -> String {
        format!("{name} is looking at files on this computer")
    }

    /// What the notification becomes when it is over.
    pub fn looked_at(name: &str) -> String {
        format!("{name} looked at files on this computer")
    }

    /// "Mac put 3 files into Documents"
    fn put(a: &Arrived) -> String {
        let into = match &a.dirs[..] {
            [one] => {
                let name = |p: &Path| p.file_name().map(|n| display_name(&n.to_string_lossy()));
                match (name(one), one.parent().and_then(name)) {
                    // Where received files go is often a folder of Glide's in Downloads.
                    (Some(n), Some(up)) if n == "Glide" => format!("{up}/{n}"),
                    (Some(n), _) => n,
                    (None, _) => one.display().to_string(),
                }
            }
            many => format!("{} folders", many.len()),
        };
        format!("{} put {} into {into}", a.name, count_files(a.files))
    }

    impl Here {
        pub fn new(ctx: Arc<HostCtx>, slot: Arc<SessionSlot>, tell: TellFn, sign: SignFn) -> Here {
            Here { ctx, slot, tell, sign, lost: Default::default(), arrived: Default::default(), told: Default::default(), together: TOGETHER, within: WITHIN }
        }

        /// Whether this is a visit that only got interrupted.
        fn is_back(&self, who: &Visitor) -> bool {
            let mut l = self.lost.lock().unwrap();
            l.retain(|_, at| at.elapsed() < SAME_VISIT);
            l.remove(&who.key).is_some()
        }

        /// Whether this visit is told about. If not, it is counted, and told with the others.
        fn may_tell(&self, who: &Visitor) -> bool {
            let (key, within) = (who.key, self.within);
            let mut all = self.told.lock().unwrap();
            let t = all.entry(key).or_default();
            t.looks.retain(|at| at.elapsed() < within);
            if t.more == 0 && t.looks.len() < OFTEN {
                t.looks.push(Instant::now());
                return true;
            }
            t.more += 1;
            if t.more == 1 {
                let wait = within.saturating_sub(t.looks[0].elapsed());
                let (all, tell, name) = (self.told.clone(), self.tell.clone(), who.name.clone());
                let later = move || {
                    std::thread::sleep(wait);
                    let n = {
                        let mut all = all.lock().unwrap();
                        let t = all.entry(key).or_default();
                        t.looks.push(Instant::now());
                        std::mem::take(&mut t.more)
                    };
                    tell(&format!("{} {n} more {}", looked_at(&name), if n == 1 { "time" } else { "times" }), SWITCH, None);
                };
                if std::thread::Builder::new().name("glide-looked".into()).spawn(later).is_err() {
                    t.more = 0;
                }
            }
            false
        }
    }

    impl Person for Here {
        fn allows_files(&self) -> bool {
            folders_on(&self.ctx.trust.current())
        }

        fn looked(&self, who: &Visitor) {
            if self.may_tell(who) {
                (self.tell)(&looks(&who.name), SWITCH, None);
            }
        }

        fn files_open(&self, who: &Visitor, lost: Arc<AtomicBool>) -> Box<dyn Send> {
            struct Open {
                sign: Option<Box<dyn Send>>,
                key: [u8; 32],
                lost: Arc<AtomicBool>,
                all: Arc<Mutex<HashMap<[u8; 32], Instant>>>,
            }
            impl Drop for Open {
                fn drop(&mut self) {
                    if self.lost.load(Ordering::SeqCst) {
                        self.all.lock().unwrap().insert(self.key, Instant::now());
                    }
                    self.sign.take();
                }
            }
            self.slot.show_files(who.id, &who.name);
            // One too many is shown like one that is back.
            let again = self.is_back(who) || !self.may_tell(who);
            let sign = (self.sign)(who, again);
            if !again && cfg!(windows) {
                (self.tell)(&looks(&who.name), SWITCH, Some(NoticeButton::Disconnect { id: who.id, after: looked_at(&who.name) }));
            }
            Box::new(Open { sign: Some(sign), key: who.key, lost, all: self.lost.clone() })
        }

        fn got_files(&self, who: &Visitor, files: u32, dir: &Path) {
            let mut all = self.arrived.lock().unwrap();
            let now = Instant::now();
            if let Some(a) = all.get_mut(&who.key) {
                a.files = a.files.saturating_add(files);
                a.last = now;
                if !a.dirs.iter().any(|d| d == dir) {
                    a.dirs.push(dir.into());
                }
                return;
            }
            all.insert(who.key, Arrived { name: who.name.clone(), files, dirs: vec![dir.into()], first: now, last: now });
            let (all, tell, key, together) = (self.arrived.clone(), self.tell.clone(), who.key, self.together);
            let (told, within, mut next) = (self.told.clone(), self.within, together / 4);
            let wait = move || loop {
                std::thread::sleep(std::mem::replace(&mut next, together / 4));
                let mut g = all.lock().unwrap();
                let Some(a) = g.get(&key) else { return };
                if a.last.elapsed() < together && a.first.elapsed() < TOLD_AFTER {
                    continue;
                }
                {
                    let mut told = told.lock().unwrap();
                    let t = &mut told.entry(key).or_default().files;
                    t.retain(|at| at.elapsed() < within);
                    if t.len() >= OFTEN {
                        next = next.max(within.saturating_sub(t[0].elapsed()));
                        continue;
                    }
                    t.push(Instant::now());
                }
                let Some(mut a) = g.remove(&key) else { return };
                drop(g);
                let text = put(&a);
                return tell("Glide", &text, a.dirs.pop().map(|dir| NoticeButton::Show { dir }));
            };
            if std::thread::Builder::new().name("glide-arrived".into()).spawn(wait).is_err() {
                self.arrived.lock().unwrap().remove(&who.key);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::host::trust::{HostConfig, TrustStore};

        type Said = Arc<Mutex<Vec<(String, String, Option<NoticeButton>)>>>;

        fn here() -> (Here, Said, Arc<Mutex<Vec<String>>>) {
            struct No;
            impl crate::host::auth::LocalConfirm for No {
                fn confirm(&self, _: &crate::host::auth::PairRequest, _: Arc<AtomicBool>) -> bool {
                    false
                }
            }
            let ctx = Arc::new(HostCtx::new(crate::identity::Identity::generate(), TrustStore::new(None, HostConfig::default()), Arc::new(No)));
            let (said, signs) = (Said::default(), Arc::<Mutex<Vec<String>>>::default());
            let (s, g) = (said.clone(), signs.clone());
            let tell: TellFn = Arc::new(move |t, x, b| s.lock().unwrap().push((t.into(), x.into(), b)));
            let sign: SignFn = Box::new(move |who, again| {
                g.lock().unwrap().push(format!("{} {again}", who.name));
                Box::new(())
            });
            let mut h = Here::new(ctx, Default::default(), tell, sign);
            h.together = Duration::from_millis(80);
            (h, said, signs)
        }

        fn who(id: u64, key: u8, name: &str) -> Visitor {
            Visitor { id, key: [key; 32], name: name.into() }
        }

        #[test]
        fn each_new_window_is_shown_and_an_interrupted_one_not_again() {
            let (h, _, signs) = here();
            let visit = |id, key, lost: bool| drop(h.files_open(&who(id, key, "Mac"), Arc::new(AtomicBool::new(lost))));
            visit(1, 1, false); // closed on purpose
            visit(2, 1, true); // new, and then lost
            visit(3, 2, true); // another computer
            visit(4, 1, true); // back
            h.lost.lock().unwrap().entry([1; 32]).and_modify(|t| *t = t.checked_sub(SAME_VISIT).unwrap());
            visit(5, 1, false); // much later
            assert_eq!(*signs.lock().unwrap(), ["Mac false", "Mac false", "Mac false", "Mac true", "Mac false"]);
        }

        #[test]
        fn files_that_follow_each_other_are_told_together() {
            let (h, said, _) = here();
            let (mac, other) = (who(1, 1, "Mac"), who(2, 2, "Studio"));
            h.got_files(&mac, 1, Path::new("/srv/a/Documents"));
            h.got_files(&other, 1, Path::new("/srv/a/Downloads/Glide"));
            h.got_files(&mac, 2, Path::new("/srv/a/Documents"));
            let until = Instant::now() + Duration::from_secs(20);
            while said.lock().unwrap().len() < 2 && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            let mut s = said.lock().unwrap().clone();
            s.sort_by(|a, b| a.1.cmp(&b.1));
            assert_eq!(s.iter().map(|s| s.1.as_str()).collect::<Vec<_>>(), ["Mac put 3 files into Documents", "Studio put 1 file into Downloads/Glide"]);
            assert_eq!(s[0].2, Some(NoticeButton::Show { dir: "/srv/a/Documents".into() }));
            let two = Arrived { name: "Mac".into(), files: 5, dirs: vec!["/a".into(), "/b".into()], first: Instant::now(), last: Instant::now() };
            assert_eq!(put(&two), "Mac put 5 files into 2 folders");
        }

        #[test]
        fn a_computer_that_comes_often_is_told_about_three_times_and_then_once() {
            let (mut h, said, signs) = here();
            (h.within, h.together) = (Duration::from_millis(1500), Duration::from_millis(4));
            let wait = |n: usize| {
                let until = Instant::now() + Duration::from_secs(20);
                while said.lock().unwrap().len() < n {
                    assert!(Instant::now() < until, "{:?}", said.lock().unwrap());
                    std::thread::sleep(Duration::from_millis(2));
                }
            };
            let texts = || said.lock().unwrap().iter().map(|s| s.0.clone() + "|" + &s.1).collect::<Vec<_>>();
            let from = Instant::now();
            for id in 0..5 {
                h.looked(&who(id, 1, "Mac"));
            }
            h.looked(&who(9, 2, "PC"));
            assert_eq!(texts().len(), 4, "three of one, and one of the other");
            drop(h.files_open(&who(6, 1, "Mac"), Default::default()));
            assert_eq!(*signs.lock().unwrap(), ["Mac true"], "quiet");
            wait(5);
            assert!(from.elapsed() >= h.within);
            assert_eq!(texts()[4], format!("Mac looked at files on this computer 3 more times|{SWITCH}"));
            assert_eq!(said.lock().unwrap()[4].2, None);

            said.lock().unwrap().clear();
            let (mac, dir) = (who(1, 1, "Mac"), Path::new("/srv/a/Documents"));
            let from = Instant::now();
            for n in 1..=3 {
                h.got_files(&mac, 1, dir);
                wait(n);
            }
            h.got_files(&mac, 2, dir);
            std::thread::sleep(Duration::from_millis(50));
            h.got_files(&mac, 3, dir);
            wait(4);
            assert!(from.elapsed() >= h.within);
            assert_eq!(texts()[3], "Glide|Mac put 5 files into Documents");
        }
    }
}
