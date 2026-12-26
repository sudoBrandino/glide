//! Clients that say anything in any order. The hub is one for all of them, behind one lock: a panic in
//! it would end the server for everybody. Its lists have to agree with each other after every message.
use super::*;
use crate::fuzz::{guard, rounds, Rng};

fn agree(hub: &Hub) {
    let mut listed = 0;
    for (id, c) in &hub.conns {
        assert!(c.calls.len() <= hub.limits.calls_per_connection && c.boxes.len() <= MAX_BOXES);
        for (number, call) in &c.calls {
            assert!(hub.calls[call].ends.contains(&(*id, *number)));
            listed += 1;
        }
    }
    assert_eq!(listed, 2 * hub.calls.len());
    assert!(hub.boxes.iter().all(|(b, id)| hub.conns[id].boxes.contains(b)));
}

#[test]
fn fuzz_clients() {
    let mut rng = Rng::new(3);
    for _ in 0..rounds() / 100 {
        let mut now = Instant::now();
        let limits = Limits { calls_per_connection: 1 + rng.below(4), rings_per_connection: 1000, rings_per_address: 1000, ..Default::default() };
        let mut hub = Hub::new(now, limits, rng.below(4) > 0, vec!["a:1".into()], 2);
        let mut clients: Vec<(u64, Inbox)> = Vec::new();
        // Numbers of calls that were told to somebody: most messages are about these.
        let mut numbers = vec![0, 1, 2, 1 << 31, 1 << 31 | 1, u32::MAX];
        for _ in 0..200 {
            if clients.len() < 2 || clients.len() < 5 && rng.below(20) == 0 {
                let (out, inbox) = outbox();
                clients.push((hub.join(now, [1, 1, 1, rng.below(3) as u8].into(), rng.below(2), out), inbox));
            }
            let i = rng.below(clients.len());
            let number = numbers[rng.below(numbers.len())].to_le_bytes();
            let place = |rng: &mut Rng| [rng.below(4) as u8; 32];
            let msg = match rng.below(16) {
                0..=3 => {
                    let n = rng.below(4);
                    [vec![1, n as u8], (0..n).flat_map(|_| place(&mut rng)).collect()].concat()
                }
                4..=7 => [&[2][..], &number, &place(&mut rng), b"ring"].concat(),
                8..=10 => [&[3][..], &number, b"yes"].concat(),
                11..=12 => [&[4][..], &number, &[2, 0, 7, 7, 1, 0, 7]].concat(),
                13 => [&[5][..], &number, &[3]].concat(),
                14 => {
                    now += Duration::from_secs([1, 16, 90_000][rng.below(3)]);
                    hub.tick(now);
                    continue;
                }
                _ => {
                    hub.leave(clients.swap_remove(i).0);
                    agree(&hub);
                    continue;
                }
            };
            let msg = if rng.below(4) == 0 { rng.mutate(&msg) } else { msg };
            guard(&msg, || {
                let ok = hub.message(now, clients[i].0, &msg);
                if ok.is_err() && rng.below(4) == 0 {
                    // The server closes the connection then.
                    hub.leave(clients.swap_remove(i).0);
                }
                agree(&hub);
            });
            for (_, inbox) in &mut clients {
                while let Some(m) = inbox.more() {
                    numbers.extend(m.get(1..5).filter(|_| m[0] == 2).map(|n| u32::from_le_bytes(n.try_into().unwrap())));
                }
            }
        }
        clients.iter().for_each(|c| hub.leave(c.0));
        assert!(hub.conns.is_empty() && hub.calls.is_empty() && hub.boxes.is_empty());
    }
}
