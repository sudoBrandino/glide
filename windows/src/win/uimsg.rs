//! Values handed from worker threads to a window's UI thread. The posted window message only
//! says "a value is queued"; the value itself waits in this process-local queue, never in
//! WPARAM/LPARAM. Any process on the same desktop can post a message to our windows, so a
//! pointer in LPARAM would be dereferenced on its say-so; a forged message here finds nothing
//! queued (or takes a legitimate value early, which its own message then finds gone).

use std::any::Any;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

/// Each value carries an id so a failed post removes its own value, not one another thread
/// queued for the same window and message in the meantime.
type Queues = HashMap<(isize, u32), VecDeque<(u64, Box<dyn Any + Send>)>>;

static QUEUES: Mutex<Option<Queues>> = Mutex::new(None);
static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Queue `v` for window `hwnd` and post `msg` to it. Returns false (and drops `v`) when the
/// window is gone.
pub fn post<T: Send + 'static>(hwnd: isize, msg: u32, v: T) -> bool {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    QUEUES.lock().unwrap().get_or_insert_with(HashMap::new).entry((hwnd, msg)).or_default().push_back((id, Box::new(v)));
    let ok = unsafe { PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0)) }.is_ok();
    if !ok {
        let mut g = QUEUES.lock().unwrap();
        if let Some(m) = g.as_mut() {
            if let Some(q) = m.get_mut(&(hwnd, msg)) {
                q.retain(|(i, _)| *i != id);
                if q.is_empty() {
                    m.remove(&(hwnd, msg));
                }
            }
        }
    }
    ok
}

/// UI thread, on `msg`: the oldest value queued for it, if any (and if it is a `T`).
pub fn take<T: 'static>(hwnd: HWND, msg: u32) -> Option<T> {
    let key = (hwnd.0 as isize, msg);
    let mut g = QUEUES.lock().unwrap();
    let m = g.as_mut()?;
    let q = m.get_mut(&key)?;
    let v = q.pop_front();
    if q.is_empty() {
        m.remove(&key);
    }
    drop(g);
    v?.1.downcast::<T>().ok().map(|b| *b)
}

/// The window is being destroyed: drop whatever is still queued for it (a later window may
/// get the same handle).
pub fn discard(hwnd: HWND) {
    if let Some(m) = QUEUES.lock().unwrap().as_mut() {
        m.retain(|&(h, _), _| h != hwnd.0 as isize);
    }
}
