//! Glide's own window on Linux: the user's computers, the settings with this computer's part, and the
//! question when another computer wants to pair. One window whose pages change, and the process ends
//! with it. The sessions are processes of their own and go on, as does the host.

mod computers;
mod host;
mod hub;
mod looks;
mod settings;
mod typing;
mod window;

use crate::app_args::AppLaunch;
use crate::host::linux::wl::Wake;
use crate::linux::decode::{self, Kind};
use crate::linux::host_command::Firewall;
use crate::linux::replaced::Files;
use crate::linux::socket;
use crate::linux::viewer::APP_ID;
use crate::seckey::confirm::{display_safe, CONFIRM_ARM_DELAY};
use crate::ui::prompt::{Answer, Mark, Middle, Prompt, Shown, WIDTH};
use crate::ui::settings::Place;
use crate::ui::theme::Palette;
use crate::ui::widgets::Kind as Button;
use egui::{vec2, Rect, Ui, UiBuilder};
use host::{Service, ThisComputer};
use hub::{Asks, Hub};
use looks::{Looks, Watch};
use settings::Known;
use std::process::ExitCode;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use window::Window;

/// How long another Glide that isn't the app (`glide host pair`) may keep its place.
const TAKE_OVER: Duration = Duration::from_secs(5);
/// How long the first picture waits for what systemd says.
const SERVICE_LIMIT: Duration = Duration::from_millis(300);
/// How often a page looks again while something is under way, and otherwise.
const SOON: Duration = Duration::from_millis(500);
const IDLE: Duration = Duration::from_secs(3);

/// From other threads to the window's.
enum News {
    /// Something about the sessions or the host.
    Changed,
    /// Glide was started again: what for, and the desktop's permission to come forward.
    Open(AppLaunch, Option<String>),
    /// A session ended before its window was there.
    NoWindow,
    Looks(Looks),
    Tailscale(Option<Box<crate::tailscale::Status>>),
    Tested(u64, Result<String, String>),
    /// The computers nearby that wait to be paired.
    Nearby(crate::nearby::List),
    /// What systemd says, and how a change went if this is after one.
    Service(Service, Option<Result<(), String>>),
    /// The firewall that is on here.
    Wall(Option<Firewall>),
    /// Why this computer's screen can't be sent.
    Mute(Option<String>),
    /// What its desktop can do, or what to know about it.
    Desk { hides: bool, note: Option<String> },
    Firewall(Result<(), String>),
    Known(Known),
    Paste(String),
}

/// Sends news and wakes the window's thread for them.
#[derive(Clone)]
struct Post(mpsc::Sender<News>, Arc<Wake>);

impl Post {
    fn send(&self, n: News) {
        if self.0.send(n).is_ok() {
            self.1.wake();
        }
    }

    #[cfg(test)]
    fn nowhere() -> Post {
        Post(mpsc::channel().0, Arc::new(Wake::new().unwrap()))
    }
}

pub fn main(l: AppLaunch) -> ExitCode {
    let token = std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty());
    // SAFETY: no other thread runs yet. What this process starts later must not use it again.
    unsafe { std::env::remove_var("XDG_ACTIVATION_TOKEN") };
    match run(l, token) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("Glide: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(l: AppLaunch, token: Option<String>) -> Result<(), String> {
    let (tx, news) = mpsc::channel();
    let wake = Arc::new(Wake::new().map_err(|e| e.to_string())?);
    let post = Post(tx, wake.clone());
    let hub = Hub::new(post.clone());
    let files = Files::here();
    let started = Instant::now();
    let _server = loop {
        let clients = hub.clone();
        match socket::serve(move |c| clients.client(c)) {
            Ok(s) => break s,
            Err(_) if socket::hand_over(l, token.clone()) => return Ok(()),
            Err(e) if started.elapsed() > TAKE_OVER => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
        }
    };

    // Side by side: none of them has to wait for another.
    let (told, service) = mpsc::channel();
    std::thread::spawn(move || told.send(host::look()));
    let looks = Looks::now();
    let mut window = Window::open("Glide", looks.palette())?;
    window.set_looks(looks.palette(), looks.text, looks.motion);
    let changed = post.clone();
    let _watch = Watch::start(looks, move |l| changed.send(News::Looks(l)));
    let known = post.clone();
    std::thread::spawn(move || {
        let fingerprint = crate::identity::load_or_create(crate::config::config_dir().as_deref()).map(|(i, _)| i.fingerprint()).unwrap_or_default();
        known.send(News::Known(Known { one_size: false, fingerprint: fingerprint.clone() }));
        known.send(News::Known(Known { one_size: decode::choose_here(&Kind::ALL).kind == Kind::Processor, fingerprint }));
    });

    let (lan, pairing) = crate::viewer_main::bench_policy(crate::config::config_dir().as_deref());
    let mut app = App {
        this: match service.recv_timeout(SERVICE_LIMIT) {
            Ok(s) => ThisComputer::new(s, post.clone()),
            Err(_) => {
                let mut t = ThisComputer::new(Service { unknown: Some("systemd hasn’t answered yet.".into()), ..Default::default() }, post.clone());
                t.refresh();
                t
            }
        },
        computers: computers::Page::new(lan, pairing, post.clone()),
        files,
        settings: None,
        question: None,
        known: Known::default(),
        focused: false,
        hub,
        post,
    };
    app.computers.refresh(&app.hub, None);
    app.computers.look_around();
    app.open(l, &mut window);
    if token.is_some() {
        window.bring_forward(token);
    }
    app.run(&mut window, &news, &wake)
}

struct App {
    computers: computers::Page,
    /// The settings are shown instead.
    settings: Option<settings::Page>,
    /// Above everything else.
    question: Option<Question>,
    this: ThisComputer,
    /// What this window runs from.
    files: Files,
    known: Known,
    focused: bool,
    hub: Arc<Hub>,
    post: Post,
}

/// What the user did on the page that is shown.
#[derive(Default)]
struct Done {
    computers: Vec<crate::ui::computers::Action>,
    settings: Vec<crate::ui::settings::Action>,
    answer: Option<Answer>,
}

impl App {
    fn run(&mut self, window: &mut Window, news: &mpsc::Receiver<News>, wake: &Wake) -> Result<(), String> {
        loop {
            let status = self.hub.status();
            let soon = self.this.waits(status.as_ref()) || !self.computers.view.facts.opening.is_empty() || (self.settings.is_some() && self.hub.has_sessions());
            let arming = self.question.as_ref().and_then(|q| q.arms_in(Instant::now()));
            window.wait([Some(if soon { SOON } else { IDLE }), arming].into_iter().flatten().min().unwrap_or(IDLE), wake)?;
            if window.closed() {
                if let Some(s) = &mut self.settings {
                    s.close(&self.hub);
                }
                return Ok(());
            }
            while let Ok(n) = news.try_recv() {
                self.on_news(window, n);
            }
            if std::mem::replace(&mut self.focused, window.focused()) != window.focused() && self.focused {
                // Much may have happened elsewhere.
                self.this.refresh();
                self.computers.refresh(&self.hub, None);
                window.redraw();
            }
            self.follow(window);
            let mut done = Done::default();
            let out = window.draw(|ui| self.ui(ui, &mut done))?;
            if let Some(url) = out.and_then(|o| o.open_url) {
                let _ = crate::linux::open(url);
            }
            self.act(window, done);
            let post = self.post.clone();
            window.paste(move |t| post.send(News::Paste(t)));
        }
    }

    /// Shows what is so now, if it isn't what is shown.
    fn follow(&mut self, window: &mut Window) {
        let status = self.hub.status();
        self.this.follow(status.is_some());
        let mut changed = self.computers.sharing(self.this.sharing(status.as_ref()));
        changed |= self.computers.look_nearby();
        changed |= self.computers.replaced(self.files.replaced());
        let opening = self.hub.opening();
        if self.computers.view.facts.opening != opening {
            self.computers.refresh(&self.hub, None);
            changed = true;
        }
        if let Some(s) = &mut self.settings {
            changed |= s.follow(&self.known, &self.this, status.as_ref());
        }
        let asks = self.hub.asks();
        if self.question.as_ref().map(|q| q.seq) != asks.as_ref().map(|a| a.seq) {
            self.question = asks.map(|a| Question::new(a, window.focused()));
            window.forget_focus();
            if self.question.is_some() {
                window.bring_forward(None);
            }
        }
        if let Some(q) = &mut self.question {
            changed |= q.look(window.focused(), Instant::now());
        }
        if changed {
            window.redraw();
        }
    }

    fn on_news(&mut self, window: &mut Window, n: News) {
        match n {
            News::Changed => self.computers.refresh(&self.hub, None),
            News::Open(l, token) => {
                self.open(l, window);
                window.bring_forward(token);
            }
            News::NoWindow => {
                self.computers.view.tell("Glide couldn’t open a window for this computer", "To see why, start Glide in a terminal and try it again.".into());
            }
            News::Looks(l) => window.set_looks(l.palette(), l.text, l.motion),
            News::Tailscale(s) => self.computers.found(&self.hub, s.map(|s| *s)),
            News::Tested(turn, r) => self.computers.view.tested(turn, r),
            News::Nearby(l) => self.computers.nearby_found(l),
            News::Service(s, changed) => {
                if let (Some(e), Some(page)) = (self.this.learned(s, changed), &mut self.settings) {
                    page.view.say(e, true);
                }
            }
            News::Firewall(r) => self.this.firewall_told(r),
            News::Wall(f) => self.this.wall_seen(f),
            News::Mute(why) => self.this.mute_seen(why),
            News::Desk { hides, note } => self.this.desk_seen(hides, note),
            News::Known(k) => self.known = k,
            News::Paste(t) => window.event(egui::Event::Paste(t)),
        }
        window.redraw();
    }

    /// Shows what a launch asked for.
    fn open(&mut self, l: AppLaunch, window: &mut Window) {
        if l.this_computer || l.pair {
            self.show_settings(Place::ThisComputer, window);
        } else if l.settings {
            self.show_settings(Place::General, window);
        } else if !l.background {
            self.show_computers(window);
        }
        if l.pair {
            self.hub.pairing(true);
        }
    }

    fn show_settings(&mut self, place: Place, window: &mut Window) {
        match &mut self.settings {
            Some(s) => s.view.go(place),
            None => self.settings = Some(settings::Page::new(place, &self.known, &self.this, self.hub.status().as_ref())),
        }
        window.forget_focus();
    }

    fn show_computers(&mut self, window: &mut Window) {
        if let Some(mut s) = self.settings.take() {
            s.close(&self.hub);
            self.computers.refresh(&self.hub, None);
            window.forget_focus();
        }
    }

    fn ui(&mut self, ui: &mut Ui, done: &mut Done) {
        if let Some(q) = &mut self.question {
            done.answer = done.answer.or(q.ui(ui));
        } else if let Some(s) = &mut self.settings {
            done.settings.extend(s.view.ui(ui));
        } else {
            done.computers.extend(self.computers.view.ui(ui));
        }
    }

    fn act(&mut self, window: &mut Window, done: Done) {
        if done.answer.is_none() && done.settings.is_empty() && done.computers.is_empty() {
            return;
        }
        window.redraw();
        if let (Some(a), Some(q)) = (done.answer, self.question.take()) {
            self.hub.answer(q.seq, a != Answer::No);
            window.forget_focus();
        }
        for a in done.settings {
            let port = self.hub.status().map_or(crate::host::DEFAULT_PORT, |s| s.port);
            let Some(s) = &mut self.settings else { break };
            match s.act(a, &self.hub, &mut self.this, port) {
                None => {}
                Some(settings::Go::Back) => self.show_computers(window),
                Some(settings::Go::Copy(what, text)) => {
                    if window.copy(&text) {
                        s.view.copied(what);
                    } else {
                        s.view.say("This desktop doesn’t let Glide use the clipboard.".into(), true);
                    }
                }
            }
        }
        for a in done.computers {
            match self.computers.act(a, &self.hub) {
                None => {}
                Some(computers::Go::Settings) => self.show_settings(Place::General, window),
                Some(computers::Go::ThisComputer) => self.show_settings(Place::ThisComputer, window),
                Some(computers::Go::Session(id)) => {
                    if !self.hub.focus(&id, || window.token()) {
                        if let Err(e) = self.hub.launch(&id) {
                            self.computers.view.tell("Glide couldn’t open a window for this computer", e);
                        }
                    }
                    self.computers.refresh(&self.hub, Some(id));
                }
            }
        }
    }
}

/// Another computer wants to control this one: its code has to be typed here. As everywhere in Glide,
/// a yes counts only after the window has been in front for a while.
struct Question {
    seq: u64,
    shown: Shown,
    front: Option<Instant>,
    armed: bool,
}

impl Question {
    fn new(a: Asks, focused: bool) -> Question {
        let prompt = Prompt {
            heading: "Let another computer control this one?".into(),
            text: format!("The computer at {} asks for it. If you started pairing there, type the 6-digit code it shows.", a.peer),
            mark: Mark::Pair,
            middle: Middle::Type(a.code),
            facts: vec![("Computer".into(), display_safe(&a.name, 64)), ("Its key".into(), a.viewer_key), ("This computer’s key".into(), a.host_key)],
            note: "Once paired, it can see this screen and use the keyboard and mouse.".into(),
            answers: vec![("Pair".into(), Button::Primary)],
            no: "Cancel".into(),
            guarded: true,
        };
        Question { seq: a.seq, shown: Shown::floating(prompt), front: focused.then(Instant::now), armed: false }
    }

    /// When a yes starts to count.
    fn arms_in(&self, now: Instant) -> Option<Duration> {
        Some(CONFIRM_ARM_DELAY.saturating_sub(now.saturating_duration_since(self.front.filter(|_| !self.armed)?)))
    }

    /// Whether it looks different now.
    fn look(&mut self, focused: bool, now: Instant) -> bool {
        self.front = if focused { self.front.or(Some(now)) } else { None };
        let on = self.front.is_some_and(|t| now.saturating_duration_since(t) >= CONFIRM_ARM_DELAY);
        let changed = std::mem::replace(&mut self.armed, on) != on;
        if changed {
            self.shown.arm(on);
        }
        changed
    }

    fn ui(&mut self, ui: &mut Ui) -> Option<Answer> {
        let all = ui.ctx().content_rect();
        ui.painter().rect_filled(all, 0.0, Palette::of(ui.ctx()).surface);
        let size = vec2(WIDTH, self.shown.height().max(200.0)).min(all.size());
        let at = Rect::from_center_size(all.center(), size);
        self.shown.ui(&mut ui.new_child(UiBuilder::new().id_salt("asks").max_rect(at)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_yes_counts_only_after_a_while_in_front() {
        let asks = Asks { seq: 1, code: "123 456".into(), name: "Mac".into(), peer: "192.168.1.5".into(), viewer_key: "ab".into(), host_key: "cd".into() };
        let mut q = Question::new(asks, false);
        let now = Instant::now();
        assert!(!q.look(false, now + Duration::from_secs(9)) && !q.armed, "never in front");
        assert!(q.arms_in(now).is_none());
        assert!(!q.look(true, now));
        assert_eq!(q.arms_in(now), Some(CONFIRM_ARM_DELAY));
        assert!(q.look(true, now + CONFIRM_ARM_DELAY) && q.armed);
        assert!(q.arms_in(now).is_none(), "nothing left to wait for");
        assert!(q.look(false, now + CONFIRM_ARM_DELAY) && !q.armed, "behind another window: from the beginning");
        assert!(!q.look(true, now + CONFIRM_ARM_DELAY * 2) && !q.armed);
    }
}
