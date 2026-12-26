//! Everything a stranger can send before the sign-in is over, to the real `accept` on a real socket of
//! 127.0.0.1: changed at the first flight, at the third message, or in the first record of somebody who
//! did the handshake right.
use super::*;
use crate::fuzz_tests::{fuzz_rng, iters, mutate};
use crate::handshake::{parse_host_preamble, ViewerHandshake, HOST_PREAMBLE_LEN, VIEWER_FLAG_PAIR_REQUEST};
use crate::host::trust::HostConfig;

struct Answers(bool);

impl LocalConfirm for Answers {
    fn confirm(&self, _: &PairRequest, _: Arc<AtomicBool>) -> bool {
        self.0
    }
}

/// The other end of one connection. An error is the host hanging up.
fn viewer(mut s: TcpStream, who: &Identity, name: &str, flags: u8, stage: usize, mut change: impl FnMut(&[u8]) -> Vec<u8>) -> std::io::Result<()> {
    let bad = |_| std::io::Error::from(std::io::ErrorKind::InvalidData);
    let mut v = ViewerHandshake::new(who.secret(), name, None, None);
    let first = v.first_flight();
    s.write_all(&if stage == 0 { change(&first) } else { first.to_vec() })?;
    if stage > 0 {
        let mut pre = [0u8; HOST_PREAMBLE_LEN];
        s.read_exact(&mut pre)?;
        let version = parse_host_preamble(&pre).map_err(bad)?;
        let mut n = [0u8; 2];
        s.read_exact(&mut n)?;
        let mut m2 = vec![0u8; u16::from_le_bytes(n).into()];
        s.read_exact(&mut m2)?;
        v.read_msg2(&m2, version).map_err(bad)?;
        let m3 = v.write_msg3(flags);
        s.write_all(&if stage == 1 { change(&m3) } else { m3.to_vec() })?;
        if stage > 1 {
            let mut sealer = Sealer::new(v.finish().send_key());
            let hello = ClientMsg::ClientHello { version: 2, codec_caps: 3, view_w: 1920, view_h: 1080, mode: 0, max_fps: 60, client_name: name.into() };
            for _ in 0..3 {
                let record = sealer.seal(&change(&hello.encode()));
                s.write_all(&if stage == 3 { change(&record) } else { record })?;
            }
        }
    }
    s.shutdown(Shutdown::Write)?;
    s.read_to_end(&mut Vec::new()).map(|_| ())
}

#[test]
fn fuzz_sign_in() {
    let (mut rng, _seed) = fuzz_rng(41);
    let paired = Identity::from_bytes([5; 32]);
    let ctx = [false, true].map(|yes| {
        let c = HostCtx::new(Identity::from_bytes([6; 32]), TrustStore::new(None, HostConfig::default()), Arc::new(Answers(yes)));
        c.trust.add("PC", &paired.public()).unwrap();
        Arc::new(c)
    });
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let names = ["", "PC", "\u{202e}\u{1b}[2J\n\0", "\u{1f600}".repeat(200).leak()];
    let mut ends = [0; 2];
    for i in 0..iters() / 30 {
        let ctx = ctx[rng.below(2)].clone();
        if rng.below(3) == 0 {
            ctx.open_pairing(Duration::from_secs(60));
        }
        let to = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        let (from, _) = l.accept().unwrap();
        // Each from another address: none has to wait.
        let peer = IpAddr::from((0x0A00_0000 | (i as u32 & 0xFF_FFFF)).to_be_bytes());
        let host = std::thread::spawn(move || accept(from, peer, &ctx).is_ok());
        let who = if rng.below(2) == 0 { paired.clone() } else { Identity::from_bytes([7 + rng.below(3) as u8; 32]) };
        let flags = [0, VIEWER_FLAG_PAIR_REQUEST, u8::MAX][rng.below(3)];
        let (name, stage) = (names[rng.below(names.len())], rng.below(4));
        // Now and then nothing is wrong, whatever the seed.
        let right = i % 10 == 0;
        let (who, flags, stage) = if right { (paired.clone(), 0, 2) } else { (who, flags, stage) };
        let _ = viewer(to, &who, name, flags, stage, |b| if right || rng.below(3) == 0 { b.to_vec() } else { mutate(b, &mut rng, &[]) });
        ends[usize::from(host.join().expect("accept panicked"))] += 1;
    }
    assert!(iters() < 3000 || ends[0] > 0 && ends[1] >= iters() / 300, "{ends:?}");
}
