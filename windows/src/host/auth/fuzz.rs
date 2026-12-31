//! Synthetic loopback viewers exercise both sign-in revisions through the real `accept`.
use super::*;
use crate::fuzz_tests::{fuzz_rng, iters, mutate, mutate_handshake_frame};
use crate::handshake::{read_msg2_frame, ViewerHandshake, HOST_PREAMBLE_LEN, VIEWER_FLAG_PAIR_REQUEST};
use crate::host::trust::HostConfig;

struct Answers(bool);

impl LocalConfirm for Answers {
    fn confirm(&self, _: &PairRequest, _: Arc<AtomicBool>) -> bool {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stage {
    Offer,
    HybridMsg1,
    Msg3,
    Hello,
    Record,
    Clean,
}

/// Half-close after the selected flight so even a truncated body ends immediately.
fn viewer(
    mut s: TcpStream, who: &Identity, name: &str, flags: u8, version: u16, stage: Stage,
    mut change: impl FnMut(&[u8]) -> Vec<u8>,
) -> std::io::Result<()> {
    let bad = |_| std::io::Error::from(std::io::ErrorKind::InvalidData);
    let start = if version == VERSION { ViewerHandshake::legacy } else { ViewerHandshake::new };
    let mut v = start(who.secret(), name, None, None);
    let first = v.first_flight();
    s.write_all(&if stage == Stage::Offer { change(&first) } else { first })?;
    if stage != Stage::Offer {
        let mut pre = [0u8; HOST_PREAMBLE_LEN];
        s.read_exact(&mut pre)?;
        assert_eq!(pre, host_preamble(version, ST_OK));
        if version == HFS_VERSION {
            let (_, extra) = v.read_selection(&pre).map_err(bad)?;
            let m1 = extra.expect("missing hybrid msg1");
            s.write_all(&if stage == Stage::HybridMsg1 { change(&m1) } else { m1 })?;
        }
    }
    if !matches!(stage, Stage::Offer | Stage::HybridMsg1) {
        let m2 = read_msg2_frame(&mut s, version)?;
        v.read_msg2(&m2, version).map_err(bad)?;
        let m3 = v.write_msg3(flags);
        s.write_all(&if stage == Stage::Msg3 { change(&m3) } else { m3 })?;
        if stage != Stage::Msg3 {
            let mut sealer = Sealer::new(v.finish().send_key());
            let hello = ClientMsg::ClientHello { version: 2, codec_caps: 3, view_w: 1920, view_h: 1080, mode: 0, max_fps: 60, client_name: name.into() };
            for _ in 0..3 {
                let record = sealer.seal(&change(&hello.encode()));
                s.write_all(&if stage == Stage::Record { change(&record) } else { record })?;
            }
        }
    }
    s.shutdown(Shutdown::Write)?;
    s.read_to_end(&mut Vec::new()).map(|_| ())
}

#[test]
fn fuzz_sign_in() {
    use Stage::*;
    // A fixed rotation makes both revisions and both msg3 paths independent of
    // the seed. Only revision 3 has a second viewer flight before msg2.
    let cases = [
        (VERSION, Msg3), (HFS_VERSION, Msg3), (HFS_VERSION, HybridMsg1),
        (VERSION, Clean), (HFS_VERSION, Clean),
        (VERSION, Offer), (HFS_VERSION, Offer),
        (VERSION, Hello), (HFS_VERSION, Hello),
        (VERSION, Record), (HFS_VERSION, Record),
    ];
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
        let host = std::thread::spawn(move || accept(from, peer, &ctx).ok().map(|a| a.handshake_version));
        let who = if rng.below(2) == 0 { paired.clone() } else { Identity::from_bytes([7 + rng.below(3) as u8; 32]) };
        let flags = [0, VIEWER_FLAG_PAIR_REQUEST, u8::MAX][rng.below(3)];
        let name = names[rng.below(names.len())];
        let (version, stage) = cases[i % cases.len()];
        let (who, flags) = if stage == Clean { (&paired, 0) } else { (&who, flags) };
        let mut reached = false;
        let result = viewer(to, who, name, flags, version, stage, |b| {
            reached = true;
            match stage {
                HybridMsg1 | Msg3 => mutate_handshake_frame(b, i / cases.len(), &mut rng),
                Clean => b.to_vec(),
                Hello | Record if rng.below(3) == 0 => b.to_vec(),
                _ => mutate(b, &mut rng, &[]),
            }
        });
        let accepted = host.join().expect("accept panicked");
        assert!(reached, "v{version} stopped before {stage:?}: {result:?}");
        match stage {
            Clean => assert_eq!(accepted, Some(version), "unmodified v{version} exchange: {result:?}"),
            Offer | HybridMsg1 | Msg3 => assert!(accepted.is_none(), "accepted v{version} without a hello"),
            Hello | Record => {}
        }
        ends[usize::from(accepted.is_some())] += 1;
    }
    assert!(iters() < 3000 || ends[0] > 0 && ends[1] >= iters() / 300, "{ends:?}");
}
