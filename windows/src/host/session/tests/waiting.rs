//! A computer that takes no input from the viewer for a moment (`InputSink::hold`).

use super::*;

/// The desk makes a picture every 10 ms until this is dropped.
struct Moving(Arc<AtomicBool>, Option<thread::JoinHandle<()>>);

impl Moving {
    fn on(desk: &Fake) -> Moving {
        let (desk, over) = (desk.clone(), Arc::new(AtomicBool::new(false)));
        let end = over.clone();
        let run = move || {
            while !end.load(Ordering::SeqCst) {
                desk.desk().pictures = vec![now_us()];
                thread::sleep(Duration::from_millis(10));
            }
        };
        Moving(over, Some(thread::spawn(run)))
    }
}

impl Drop for Moving {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
        let _ = self.1.take().unwrap().join();
    }
}

fn key(usage: u8, down: bool) -> ClientMsg {
    ClientMsg::Key { hid_usage: usage.into(), down }
}

fn pressed(usage: u8, down: bool) -> InputEvent {
    InputEvent::Key { usage: usage.into(), down }
}

fn hold(desk: &Fake, on: bool, turn: u32) {
    desk.desk().hold = Hold { on, turn, types: false };
}

#[test]
fn pictures_and_answers_go_on_while_input_waits() {
    let desk = Fake::default();
    let mut v = Viewer::new(&desk, CAP_H264_420);
    v.config();
    let _moving = Moving::on(&desk);
    v.send(key(4, true));
    desk.wait("a key", |d| d.input == [pressed(4, true)]);
    hold(&desk, true, 0);
    let from = Instant::now();
    let (mut picture, mut answer, mut picture_gap, mut answer_gap) = (from, from, Duration::ZERO, Duration::ZERO);
    let mut sent = Vec::new();
    for n in 0.. {
        if from.elapsed() > Duration::from_millis(2600) {
            break;
        }
        // Somebody who types and moves the mouse without a pause.
        let (usage, down) = (5 + (n / 2 % 20) as u8, n % 2 == 0);
        v.send(key(usage, down));
        v.send(ClientMsg::MouseMove { x: 0.5, y: 0.5 });
        sent.extend([pressed(usage, down), InputEvent::MouseMove { x: 0.5, y: 0.5 }]);
        v.send(ClientMsg::Ping { client_time_us: n });
        // Until its own answer.
        while !matches!(v.recv(), HostMsg::Pong { client_time_us, .. } if client_time_us == n) {
            picture_gap = picture_gap.max(picture.elapsed());
            picture = Instant::now();
        }
        answer_gap = answer_gap.max(answer.elapsed());
        answer = Instant::now();
        thread::sleep(Duration::from_millis(20));
    }
    assert!(picture_gap < Duration::from_millis(700) && answer_gap < Duration::from_millis(700), "no picture for {picture_gap:?}, no answer for {answer_gap:?}");
    assert_eq!(desk.desk().input, [pressed(4, true)], "it is held back");
    v.send(ClientMsg::ReleaseAll);
    sent.push(InputEvent::ReleaseAll);
    hold(&desk, false, 0);
    desk.wait("what waited", |d| d.input.last() == Some(&InputEvent::ReleaseAll));
    assert_eq!(desk.desk().input[1..], sent[..], "all of it, in order");
    v.leave();
}

/// Whatever reached the desktop would look as if the viewer went on using it.
#[test]
fn nothing_reaches_the_desktop_while_input_waits() {
    let desk = Fake::default();
    let mut v = Viewer::new(&desk, CAP_H264_420);
    v.config();
    let down: Vec<_> = (4..24).map(|k| pressed(k, true)).collect();
    (4..24).for_each(|k| v.send(key(k, true)));
    desk.wait("the keys", |d| d.input == down && d.retries > 0);
    assert_eq!(desk.desk().held_back, 0);
    hold(&desk, true, 0);
    // Without anything from the viewer.
    desk.wait("letting go of them", |d| d.held_back == 1);
    let retries = desk.desk().retries;
    for k in 4..16 {
        v.send(key(k, false));
        thread::sleep(Duration::from_millis(100));
    }
    v.send(ClientMsg::ReleaseAll);
    v.send(ClientMsg::Ping { client_time_us: 1 });
    v.next(|m| matches!(m, HostMsg::Pong { .. }).then_some(()));
    {
        let d = desk.desk();
        assert_eq!((&d.input, d.held_back, d.retries), (&down, 1, retries));
    }
    hold(&desk, false, 0);
    desk.wait("what waited", |d| d.input.len() == 33 && d.retries > retries);
    hold(&desk, true, 0);
    desk.wait("the next time", |d| d.held_back == 2);
    v.leave();
}

#[test]
fn a_session_that_ends_while_input_waits_ends_at_once() {
    for by_the_viewer in [true, false] {
        let desk = Fake::default();
        let mut v = Viewer::new(&desk, CAP_H264_420);
        v.config();
        v.send(key(4, true));
        desk.wait("a key", |d| d.input.len() == 1);
        hold(&desk, true, 0);
        v.send(key(5, true));
        v.send(ClientMsg::Ping { client_time_us: 1 });
        v.next(|m| matches!(m, HostMsg::Pong { .. }).then_some(()));
        let at = Instant::now();
        if by_the_viewer {
            v.s.shutdown(std::net::Shutdown::Both).unwrap();
            v.join();
        } else {
            v.leave();
        }
        assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
        // `finish` lets go of the first key, and the second one was never pressed.
        assert!(desk.desk().finished);
        assert_eq!(desk.desk().input, [pressed(4, true)]);
    }
}

#[test]
fn what_waited_for_a_desktop_that_is_locked_now_only_lets_go() {
    let desk = Fake::default();
    let mut v = Viewer::new(&desk, CAP_H264_420);
    v.config();
    v.send(key(4, true));
    desk.wait("a key", |d| d.input.len() == 1);
    hold(&desk, true, 0);
    for m in [key(5, true), key(5, false), key(4, false), key(0xE1, true), key(0xE1, false), ClientMsg::Ping { client_time_us: 1 }] {
        v.send(m);
    }
    v.next(|m| matches!(m, HostMsg::Pong { .. }).then_some(()));
    hold(&desk, false, 1);
    desk.wait("the releases", |d| d.input.len() == 4);
    v.send(key(6, true));
    desk.wait("the next key", |d| d.input.len() == 5);
    assert_eq!(desk.desk().input, [pressed(4, true), pressed(5, false), pressed(4, false), pressed(0xE1, false), pressed(6, true)]);
    v.leave();
}
