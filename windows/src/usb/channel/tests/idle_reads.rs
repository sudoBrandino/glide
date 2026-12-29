// §8.5 rule 7. An outstanding read can idle indefinitely. A submit held behind
// cancelled buffers is different, even if real timeouts caused the cancellations.
use super::*;
use crate::usb::usbip::USBIP_ECONNRESET;

#[test]
fn idle_read_can_resume_but_an_unbounded_unlink_loop_still_stops() {
    for (length, first_held) in [(USB_URB_MAX, 21), (64 << 10, 321), (64, 1089)] {
        let start = Instant::now();
        let (mut v, device) = attached(start);
        let mut now = start;
        let mut seq = 1;
        for round in 0..2 {
            for poll in 1..=first_held {
                let read = build::submit(seq, DEVID, 1, 1, length, [0; 8], &[], if length == 64 { 4 } else { 0 });
                v.receive(UsbMsg::Data { device, data: read.clone() }, now);
                if poll == first_held {
                    assert!(v.take_commands(device).is_empty());
                    assert_eq!(v.next_deadline(), Some(now + USB_HOLD_TIMEOUT));
                    v.tick(now + USB_HOLD_TIMEOUT);
                    assert!(matches!(v.poll_control(), Some(UsbMsg::Detach { reason: USB_PROTOCOL, .. })));
                    break;
                }
                assert_eq!(v.take_commands(device), read);
                assert!(matches!(v.poll_control(), Some(UsbMsg::Ack { .. })));
                assert!(v.next_deadline().is_none());
                // On the first pass let the last legal read finish. That completion
                // must restore the entire budget for the second pass.
                if round == 0 && poll == first_held - 1 {
                    now += Duration::from_secs(3600);
                    v.tick(now);
                    assert!(v.is_attached(device));
                    let reply = build::ret_submit(seq, 0, 1, &[42]);
                    v.from_usbipd(device, &reply, now);
                    assert_eq!(v.poll_data(), Some((UsbMsg::Data { device, data: reply }, true)));
                    assert_eq!(v.open[&device].gate.pending().requests(), 0);
                    seq += 1;
                    break;
                }
                let unlink = build::unlink(seq + 1, DEVID, seq);
                v.receive(UsbMsg::Data { device, data: unlink.clone() }, now);
                assert_eq!(v.take_commands(device), unlink);
                assert!(matches!(v.poll_control(), Some(UsbMsg::Ack { .. })));
                v.from_usbipd(device, &build::ret_unlink(seq + 1, USBIP_ECONNRESET), now);
                assert!(v.poll_data().is_some());
                seq += 2;
            }
        }
        assert!(!v.is_attached(device));
    }
}
