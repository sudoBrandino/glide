// Exercise the Windows encoder's pure bookkeeping on every test host.
#[path = "../src/host/win/encoder_state.rs"]
mod state;

use glide::{annexb, protocol};
use protocol::Codec;
use state::{contains_picture, nv12_layout, output_wait, InFlight, InFlightQueue, InputKind, NotedOnce, Refinements};
use std::time::{Duration, Instant};

fn entry(pts: i64) -> InFlight {
    InFlight { pts, capture_us: 42, request_gen: 3, submitted: Instant::now(), kind: InputKind::Picture }
}

#[test]
fn a_buffering_encoder_gets_another_input_without_a_quarter_second_wait() {
    assert_eq!(output_wait(10), Duration::from_millis(16));
    assert_eq!(output_wait(120), Duration::from_micros(8333));
    let mut q = InFlightQueue::default();
    let now = Instant::now();
    let idle = Duration::from_millis(50);
    assert_eq!(q.capture_wait(idle), idle);
    q.push(InFlight { submitted: now, kind: InputKind::Keyframe, ..entry(0) });
    assert_eq!(q.capture_wait(idle), Duration::from_millis(2));
    assert_eq!(q.capture_wait(Duration::ZERO), Duration::ZERO);
    assert!(q.forcing(3));
    assert!(!q.forcing(4), "a newer request still needs an IDR");
    assert!(!q.flush_due(now + output_wait(60)));
    let later = now + Duration::from_millis(34);
    assert!(q.flush_due(later));
    q.push(InFlight { submitted: later, kind: InputKind::Filler, ..entry(1) });
    assert!(!q.flush_due(later));
    assert!(!q.take(Some(0)).unwrap().kind.repeated());
    assert!(!q.forcing(3));
    assert!(!q.awaiting_picture());
    assert_eq!(q.capture_wait(idle), idle);
    assert!(!q.flush_due(later + Duration::from_secs(2)), "never flush a filler by itself");
    assert!(q.take(Some(1)).unwrap().kind.repeated());
}

#[test]
fn idle_refinement_is_bounded_and_a_refresh_can_itself_need_a_filler() {
    let now = Instant::now();
    let mut budget = Refinements::default();
    budget.picture(now - Duration::from_millis(500));
    assert!(!budget.take(now), "an isolated change needs no refresh");
    budget.picture(now - Duration::from_millis(16));
    budget.picture(now);
    let later = now + Duration::from_millis(120);
    assert!(!budget.take(later - Duration::from_millis(1)));
    for _ in 0..10 {
        assert!(budget.take(later));
    }
    assert!(!budget.take(later + Duration::from_secs(10)));
    budget.picture(later + Duration::from_secs(11));
    assert!(!budget.take(later + Duration::from_secs(12)), "a caret blink doesn't restart refinement");
    let mut q = InFlightQueue::default();
    q.push(InFlight { submitted: now, kind: InputKind::Refresh, request_gen: 0, ..entry(1) });
    q.push(entry(2));
    assert!(!q.take(Some(2)).unwrap().kind.repeated());
    assert!(q.flush_due(later));
    let f = q.take(Some(1)).unwrap();
    assert!(f.kind.repeated());
    assert_eq!((f.capture_us, f.request_gen), (42, 0));
}

#[test]
fn extra_outputs_do_not_release_another_texture() {
    let mut q = InFlightQueue::default();
    let first = entry(0);
    let captured_at = first.submitted;
    q.push(first);
    q.push(entry(10));
    assert!(q.take(None).is_none());
    assert!(q.take(Some(7)).is_none());
    assert_eq!(q.span(), 2);
    let frame = q.take(Some(0)).unwrap();
    assert_eq!((frame.capture_us, frame.request_gen, frame.kind), (42, 3, InputKind::Picture));
    assert_eq!(frame.submitted, captured_at);
    assert!(q.take(Some(0)).is_none());
    assert_eq!(q.span(), 1);
    assert_eq!(q.pending().next().unwrap().pts, 10);
}

#[test]
fn out_of_order_completion_cannot_wrap_the_ring_over_an_older_input() {
    let mut q = InFlightQueue::default();
    q.push(entry(0));
    q.push(entry(10));
    assert_eq!(q.take(Some(10)).unwrap().pts, 10);
    assert_eq!(q.span(), 2);
    assert_eq!(q.take(Some(0)).unwrap().pts, 0);
    assert_eq!(q.span(), 0);
}

#[test]
fn software_timestamp_history_stays_bounded() {
    let mut q = InFlightQueue::default();
    for pts in 0..4 {
        q.push(entry(pts));
    }
    q.take(Some(2));
    q.keep_recent(2);
    assert_eq!(q.span(), 1);
    assert_eq!(q.pending().next().unwrap().pts, 3);
}

#[test]
fn parameter_sets_are_not_pictures_even_with_a_timestamp() {
    assert!(!contains_picture(&[0, 0, 1, 0x67, 0, 0, 1, 0x68], Codec::H264));
    assert!(contains_picture(&[0, 0, 0, 1, 0x67, 0, 0, 1, 0x65], Codec::H264));
    assert!(!contains_picture(&[0, 0, 0, 1, 0x40, 1], Codec::Hevc));
    assert!(contains_picture(&[0, 0, 0, 1, 0x26, 1], Codec::Hevc));
}

#[test]
fn nv12_layout_checks_packed_length_and_mapped_offsets() {
    assert_eq!(nv12_layout(1920, 1080, 2048), Some((1620, 3_110_400)));
    assert_eq!(nv12_layout(2, 2, 2), Some((3, 6)));
    for (w, h, pitch) in [(0, 2, 2), (2, 0, 2), (2, 3, 2), (3, 2, 3), (4, 4, 3),
        (65536, 65536, 65536), (2, usize::MAX - 1, 2), (2, 4, usize::MAX)] {
        assert_eq!(nv12_layout(w, h, pitch), None);
    }
}

#[test]
fn notes_are_logged_once_per_encoder() {
    static NOTED: NotedOnce = NotedOnce::new();
    assert!(NOTED.first("NVIDIA HEVC Encoder MFT"));
    assert!(!NOTED.first("NVIDIA HEVC Encoder MFT"), "not again next session");
    assert!(NOTED.first("Intel Quick Sync Video H.264 Encoder MFT"), "another encoder is its own note");
    for i in 0..100 {
        NOTED.first(&format!("encoder {i}"));
    }
    // Past the bound nothing more is stored, but a new name still gets its note and a
    // remembered one stays quiet.
    assert!(NOTED.first("one too many"), "a new encoder past the bound is still noted");
    assert!(!NOTED.first("NVIDIA HEVC Encoder MFT"), "remembered past the bound");
}
