//! Who takes pictures of the display that Glide makes (`fit::OUTPUT`). Hyprland 0.57 crashes when it is asked for
//! a picture of a display that it has removed, and everything open there is lost. So this one is only removed when
//! nobody here takes pictures of it any more.

use super::fit::OUTPUT;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// For `fit::OUTPUT`.
pub static USES: Uses = Uses::new();

type Wake = Box<dyn Fn() + Send>;

struct Inner {
    /// It is about to be removed.
    going: bool,
    next: u64,
    /// Each with what wakes it, to look at `Use::over`.
    all: Vec<(u64, Wake)>,
}

pub struct Uses {
    inner: Mutex<Inner>,
    fewer: Condvar,
}

impl Uses {
    pub const fn new() -> Uses {
        Uses { inner: Mutex::new(Inner { going: false, next: 0, all: Vec::new() }), fewer: Condvar::new() }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Before looking for `display` on a connection of its own (None: whichever is the main one). The answer has to
    /// live longer than that connection. Err = it is being removed.
    pub fn begin(&'static self, display: Option<&str>, wake: impl Fn() + Send + 'static) -> Result<Option<Use>, String> {
        if display.is_some_and(|d| d != OUTPUT) {
            return Ok(None);
        }
        let mut i = self.lock();
        if i.going {
            return Err("the viewer's screen is being removed".into());
        }
        i.next += 1;
        let id = i.next;
        i.all.push((id, Box::new(wake)));
        Ok(Some(Use(self, id)))
    }

    /// Asks all of them to end and waits for that. While the answer lives, none begins.
    pub fn end(&'static self, limit: Duration) -> Result<Going, String> {
        let mut i = self.lock();
        i.going = true;
        let going = Going(self);
        i.all.iter().for_each(|(_, wake)| wake());
        let (i, _) = self.fewer.wait_timeout_while(i, limit, |i| !i.all.is_empty()).unwrap_or_else(|e| e.into_inner());
        let left = i.all.len();
        // `Going` needs it.
        drop(i);
        if left == 0 { Ok(going) } else { Err("a picture of the viewer's screen is still being taken".into()) }
    }
}

/// A connection that may ask for pictures of the display.
pub struct Use(&'static Uses, u64);

impl Use {
    /// It has to end now: no more requests, and drop this after the connection.
    pub fn over(&self) -> bool {
        self.0.lock().going
    }
}

impl Drop for Use {
    fn drop(&mut self) {
        self.0.lock().all.retain(|(id, _)| *id != self.1);
        self.0.fewer.notify_all();
    }
}

pub struct Going(&'static Uses);

impl Drop for Going {
    fn drop(&mut self) {
        self.0.lock().going = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn the_display_goes_when_nobody_takes_pictures_of_it() {
        static U: Uses = Uses::new();
        const SHORT: Duration = Duration::from_millis(50);
        assert!(U.begin(Some("DP-1"), || ()).unwrap().is_none(), "another one doesn't matter");
        drop(U.end(SHORT).unwrap());
        let (woken, wakes) = mpsc::channel();
        let using = U.begin(Some(OUTPUT), move || woken.send(()).unwrap()).unwrap().unwrap();
        let main = U.begin(None, || ()).unwrap().unwrap();
        assert!(!using.over());
        assert!(U.end(SHORT).is_err(), "nobody listened");
        assert!(wakes.try_recv().is_ok());
        assert!(!using.over(), "it stays, so that goes on");
        drop(main);
        let ends = std::thread::spawn(move || {
            wakes.recv().unwrap();
            assert!(using.over());
            assert!(U.begin(Some(OUTPUT), || ()).is_err() && U.begin(None, || ()).is_err());
            assert!(U.begin(Some("DP-1"), || ()).is_ok());
            std::thread::sleep(SHORT);
        });
        let going = U.end(Duration::from_secs(10)).unwrap();
        ends.join().unwrap();
        assert!(U.begin(Some(OUTPUT), || ()).is_err());
        drop(going);
        assert!(U.begin(Some(OUTPUT), || ()).unwrap().is_some());
    }
}
