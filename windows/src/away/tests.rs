//! Against docs/away-vectors.json (made by tools/glide_away.py).
use super::keys::{Pair, Status};
use super::link::Link;
use super::wire::{self, Frame, FromServer, PacketKey};
use crate::identity::Identity;
use crate::util::{hex, unhex};
use serde_json::Value;

fn vectors() -> Value {
    serde_json::from_str(include_str!("../../../docs/away-vectors.json")).unwrap()
}
fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}
fn b(v: &Value) -> Vec<u8> {
    unhex(s(v))
}
fn arr<const N: usize>(v: &Value) -> [u8; N] {
    b(v).try_into().unwrap()
}
fn list(v: &Value) -> &Vec<Value> {
    v.as_array().unwrap()
}
fn num(v: &Value) -> u64 {
    v.as_u64().unwrap()
}

fn pairs(v: &Value) -> (Pair, Pair) {
    let k = &v["keys"];
    let host = Identity::from_bytes(arr(&k["host_private"]));
    let viewer = Identity::from_bytes(arr(&k["viewer_private"]));
    assert_eq!(host.public(), arr(&k["host_public"]));
    assert_eq!(viewer.public(), arr(&k["viewer_public"]));
    (Pair::host(&host, &viewer.public()).unwrap(), Pair::viewer(&viewer, &host.public()).unwrap())
}

#[test]
fn links() {
    for l in list(&vectors()["links"]) {
        let (got, want) = (Link::parse(s(&l["text"])), &l["is"]);
        assert_eq!(got.is_some(), !want.is_null(), "{}", l["text"]);
        let Some(got) = got else { continue };
        assert_eq!((got.tls(), got.origin().as_str(), got.key()), (want["tls"].as_bool().unwrap(), s(&want["origin"]), s(&want["key"])));
        assert_eq!(got.to_string(), s(&want["text"]));
        assert_eq!(Link::parse(&got.to_string()).as_ref(), Some(&got));
        assert!(!format!("{got:?}").contains(got.key()), "the key stays out of logs");
    }
}

#[test]
fn keys_of_a_pair() {
    let v = vectors();
    let k = &v["keys"];
    let (h, w) = pairs(&v);
    for p in [&h, &w] {
        assert_eq!(p.parts().map(|x| hex(x)), [s(&k["pair"]), s(&k["ring_key"]), s(&k["ans_key"])]);
        for o in list(&k["boxes"]) {
            assert_eq!(hex(&p.box_at(s(&o["origin"]))), s(&o["box"]));
        }
        let t = p.tunnel(&arr(&k["n_v"]), &arr(&k["n_h"]));
        assert_eq!([hex(&*t.v2h), hex(&*t.h2v)], [s(&k["key_v2h"]), s(&k["key_h2v"])]);
    }
}

#[test]
fn keys_of_low_order_are_refused() {
    let v = vectors();
    let own = Identity::from_bytes(arr(&v["keys"]["host_private"]));
    for low in list(&v["low_order_public_keys"]) {
        assert!(Pair::host(&own, &arr(low)).is_none() && Pair::viewer(&own, &arr(low)).is_none(), "{low}");
    }
}

#[test]
fn rings_and_answers() {
    let v = vectors();
    let (h, w) = pairs(&v);
    let (r, a) = (&v["ring"], &v["answer"]);
    let (at, n_v) = (arr(&r["box"]), arr(&r["n_v"]));
    assert_eq!(hex(&w.seal_ring_with(arr(&r["nonce"]), &at, &n_v)), s(&r["sealed"]));
    assert_eq!(hex(&h.seal_answer_with(arr(&a["nonce"]), &at, &n_v, Status::Yes, &arr(&a["n_h"]))), s(&a["sealed"]));
    for x in list(&v["open_ring"]) {
        assert_eq!(h.open_ring(&at, &b(&x["sealed"])).map(|n| hex(&n)).as_deref(), x["n_v"].as_str(), "{}", x["name"]);
    }
    for x in list(&v["open_answer"]) {
        let want = (!x["is"].is_null()).then(|| {
            let status = [Status::Yes, Status::Busy, Status::NotNow][num(&x["is"]["status"]) as usize];
            (status, arr(&x["is"]["n_h"]))
        });
        assert_eq!(w.open_answer(&at, &n_v, &b(&x["sealed"])), want, "{}", x["name"]);
    }
    let (one, two) = (w.seal_ring(&at, &n_v), w.seal_ring(&at, &n_v));
    assert_ne!(one, two, "a new nonce each time");
    assert_eq!(h.open_ring(&at, &one), Some(n_v));
}

#[test]
fn meeting_messages() {
    let v = vectors();
    for x in list(&v["meet"]) {
        let (m, bytes) = (&x["message"], b(&x["bytes"]));
        let call = m["call"].as_u64().unwrap_or(0) as u32;
        let got = wire::from_server(&bytes);
        match s(&m["type"]) {
            "welcome" => {
                let stun = list(&m["stun"]).iter().map(|x| s(x).to_string()).collect();
                let want = wire::Welcome { relays: num(&m["flags"]) & 1 != 0, relay_kbps: num(&m["relay_kbps"]) as u32, stun };
                assert_eq!(got, Some(FromServer::Welcome(want)));
            }
            "wait" => assert_eq!(wire::wait(&list(&m["boxes"]).iter().map(arr).collect::<Vec<_>>()), bytes),
            "ring" => {
                let (at, sealed) = (arr(&m["box"]), b(&m["sealed"]));
                assert_eq!(wire::ring(call, &at, &sealed), bytes);
                assert_eq!(got, Some(FromServer::Ring { call, at, sealed: &sealed }));
            }
            "answer" => {
                let sealed = b(&m["sealed"]);
                assert_eq!(wire::answer(call, &sealed), bytes);
                assert_eq!(got, Some(FromServer::Answer { call, sealed: &sealed }));
            }
            "data" => {
                let want: Vec<_> = list(&m["packets"]).iter().map(b).collect();
                let mut msg = Vec::new();
                assert!(want.iter().all(|p| wire::add_data(&mut msg, call, p)));
                assert_eq!(msg, bytes);
                let Some(FromServer::Data { call: c, packets }) = got else { panic!("{got:?}") };
                assert_eq!((c, wire::packets(packets).map(<[u8]>::to_vec).collect::<Vec<_>>()), (call, want));
            }
            "end" => {
                assert_eq!(wire::end(call, num(&m["reason"]) as u8), bytes);
                assert_eq!(got, Some(FromServer::End { call, why: wire::End::Left }));
            }
            other => panic!("{other}"),
        }
    }
    for bad in list(&v["meet_bad"]) {
        // The app never gets a `Wait`, and passes over types it doesn't know.
        assert!(matches!(wire::from_server(&b(bad)), None | Some(FromServer::Other)), "{bad}");
    }
    let mut msg = Vec::new();
    while wire::add_data(&mut msg, 1, &[0; wire::MAX_PACKET]) {}
    assert!(msg.len() <= wire::MAX_DATA && wire::from_server(&msg).is_some());
}

fn frame<'a>(f: &Value, data: &'a mut Vec<u8>) -> Frame<'a> {
    match s(&f["type"]) {
        "pad" => Frame::Pad(num(&f["len"]) as usize),
        "ping" => Frame::Ping(num(&f["id"])),
        "pong" => Frame::Pong(num(&f["id"])),
        "stream" => {
            *data = b(&f["data"]);
            Frame::Stream { offset: num(&f["offset"]), data }
        }
        "finish" => Frame::Finish(num(&f["length"])),
        "ack" => Frame::Ack {
            largest: num(&f["largest"]),
            delay_us: num(&f["delay_us"]) as u32,
            credit: num(&f["credit"]),
            ranges: list(&f["ranges"]).iter().map(|r| (num(&r[0]) as u32, num(&r[1]) as u32)).collect(),
        },
        "addresses" => Frame::Addresses(list(&f["list"]).iter().map(|a| s(a).parse().unwrap()).collect()),
        "close" => Frame::Close(num(&f["reason"]) as u8),
        other => panic!("{other}"),
    }
}

#[test]
fn tunnel_packets() {
    let v = vectors();
    for p in list(&v["packets"]) {
        let key = PacketKey::new(&arr(&v["keys"][format!("key_{}", s(&p["dir"]))]));
        let mut plain = Vec::new();
        for f in list(&p["frames"]) {
            frame(f, &mut Vec::new()).put(&mut plain);
        }
        assert_eq!(hex(&plain), s(&p["plain"]));
        let sealed = key.seal(num(&p["seq"]), &plain);
        assert_eq!(hex(&sealed), s(&p["packet"]));
        assert_eq!(PacketKey::claimed(&sealed), Some(num(&p["seq"])));
        for i in 0..sealed.len() {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert_eq!(key.open(&mut bad), None);
        }
        assert_eq!(key.open(&mut sealed.clone()), Some(&plain[..]));
        check_frames(&plain, &p["frames"]);
    }
    for x in list(&v["frames_bad"]) {
        check_frames(&b(&x["plain"]), &x["frames"]);
    }
}

fn check_frames(plain: &[u8], want: &Value) {
    let got: Vec<_> = wire::frames(plain).collect();
    assert_eq!(got.len(), list(want).len(), "{want}");
    for (g, w) in got.iter().zip(list(want)) {
        assert_eq!(*g, frame(w, &mut Vec::new()));
    }
}

#[test]
fn addresses_never_sent_to() {
    for x in list(&vectors()["may_send"]) {
        let a = std::net::SocketAddr::new(s(&x["ip"]).parse().unwrap(), num(&x["port"]) as u16);
        assert_eq!(wire::may_send(&a), x["ok"].as_bool().unwrap(), "{a}");
    }
}

#[test]
fn the_handover_message() {
    use crate::protocol::{AwayServer, ClientMsg, HostMsg, MSG_AWAY_SERVER};
    for v in list(&vectors()["handover"]) {
        let (bytes, is) = (b(&v["message"]), &v["is"]);
        let want = (!is.is_null()).then(|| match num(&is["state"]) {
            0 => AwayServer::None,
            1 => AwayServer::At(s(&is["link"]).into()),
            _ => AwayServer::Off,
        });
        let host = match HostMsg::decode_slice(&bytes).unwrap() {
            HostMsg::AwayServer(m) => Some(m),
            m => {
                assert_eq!(m, HostMsg::Unknown { msg_type: MSG_AWAY_SERVER });
                None
            }
        };
        let viewer = match ClientMsg::decode(&bytes) {
            Ok(ClientMsg::AwayServer(m)) => Some(m),
            r => r.map(|m| panic!("{m:?}")).ok(),
        };
        assert_eq!((&host, &viewer), (&want, &want), "{}", s(&v["message"]));
        if let Some(m) = want {
            assert!(bytes.starts_with(&HostMsg::AwayServer(m.clone()).encode()) && bytes.starts_with(&ClientMsg::AwayServer(m).encode()));
        }
    }
}
