//! A session's side of the link to Glide's window (`linux::socket`, messages in `crate::ipc`): the
//! window's list shows what this session is doing, Connect there brings this window forward, and what
//! the user changes in the settings holds here at once. The link comes back by itself when Glide is
//! opened again.

use super::socket::{self, Conn};
use crate::ipc::{Msg, Role, SessionState, VERSION};
use crate::settings::Live;
use std::process::{Command, Stdio};
use std::os::unix::process::CommandExt;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const AGAIN: Duration = Duration::from_secs(2);

/// What Glide's window wants of the session.
#[derive(Clone, Debug, PartialEq)]
pub enum Wish {
    /// Come forward, with the desktop's permission if there is one.
    Focus(Option<String>),
    Settings(Vec<Live>),
    Quit,
}

struct State {
    conn: Option<Arc<Conn>>,
    doing: SessionState,
    /// Glide wants to hear about it.
    follows: bool,
}

#[derive(Clone)]
pub struct Link(Arc<Mutex<State>>);

impl Link {
    /// `id`: the saved computer; None for one that was given by its address.
    pub fn start(id: Option<String>, wish: impl Fn(Wish) + Send + 'static) -> Link {
        let link = Link(Arc::new(Mutex::new(State { conn: None, doing: SessionState::Connecting, follows: false })));
        let l = link.clone();
        std::thread::spawn(move || loop {
            if let Ok(c) = socket::connect(0) {
                l.serve(c, id.clone(), &wish);
            }
            std::thread::sleep(AGAIN);
        });
        link
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn serve(&self, c: Arc<Conn>, id: Option<String>, wish: &impl Fn(Wish)) {
        let hello = Msg::Hello { v: VERSION, role: Role::Session, pid: std::process::id(), id, version: env!("CARGO_PKG_VERSION").into() };
        if c.send(&hello).is_err() {
            return;
        }
        self.state().conn = Some(c.clone());
        let mut subscription = None;
        let r = c.read_loop(|m| match m {
            Msg::WatchIdentities {} if subscription.is_none() => {
                let pipe = c.clone();
                subscription = crate::identity_details::subscribe(crate::own_key::Role::Viewer, move |msg| pipe.send(&msg).is_ok());
            }
            Msg::Focus { token } => wish(Wish::Focus(token)),
            Msg::Settings { live } => wish(Wish::Settings(live)),
            Msg::Quit {} => wish(Wish::Quit),
            Msg::Follow {} => {
                let mut st = self.state();
                st.follows = true;
                let _ = c.send(&Msg::SessionState { state: st.doing });
            }
            _ => {}
        });
        if let Err(e) = r {
            crate::viewer_log!("link to Glide's window: {e}");
        }
        let mut st = self.state();
        (st.conn, st.follows) = (None, false);
    }

    /// The session is doing `now`. Costs nothing if it did before.
    pub fn report(&self, now: SessionState) {
        let mut st = self.state();
        if std::mem::replace(&mut st.doing, now) != now && st.follows {
            if let Some(c) = &st.conn {
                let _ = c.send(&Msg::SessionState { state: now });
            }
        }
    }
}

/// Opens Glide's window, or brings it forward: with the settings, or the computers as it is.
pub fn open_app(settings: bool, token: Option<String>) -> Result<(), String> {
    let mut c = Command::new(super::program()?);
    if settings {
        c.arg(crate::app_args::SETTINGS_FLAG);
    }
    if let Some(t) = token {
        c.env("XDG_ACTIVATION_TOKEN", t);
    }
    // It stays when this session ends.
    let mut child = c.stdin(Stdio::null()).process_group(0).spawn().map_err(|e| e.to_string())?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
