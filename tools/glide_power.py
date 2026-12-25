#!/usr/bin/env python3
"""Reference for power, wake and the privacy screen (docs/PROTOCOL.md §12): every message, messages
that must be refused, wake packets, and which card is woken from which network.

  python3 tools/glide_power.py --vectors OUT     write docs/power-vectors.json
  python3 tools/glide_power.py --selftest

Written from the text of the protocol, independently of the Rust and Swift code.
"""
import ipaddress, json, struct, sys

CAP_POWER = 1 << 25
LOCK, SLEEP, SIGN_OUT, RESTART, SHUT_DOWN = range(5)
UNLOCKS = 1
AVAILABLE, IGNORES_LOCAL, PARTS_SHOW, ENDS_ON_USE, LOCKS, PASSWORD_UNKNOWN = 1, 2, 4, 8, 16, 32
KIND_UNKNOWN, KIND_WIRED, KIND_WIFI = range(3)
WAKE_UNKNOWN, WAKE_ON, WAKE_OFF = range(3)
MAX_CARDS = 4


def mac_bytes(text):
    return bytes.fromhex(text.replace(":", ""))


def card(mac, ip, kind=KIND_WIRED, wake=WAKE_UNKNOWN):
    return {"mac": mac, "kind": kind, "wake": wake, "ip": ip}


def power_caps(actions, flags, privacy, cards=()):
    out = struct.pack("<BBBBB", 0xD0, actions, flags, privacy, len(cards))
    for c in cards:
        out += mac_bytes(c["mac"]) + bytes([c["kind"], c["wake"]]) + ipaddress.IPv4Address(c["ip"]).packed
    return out


def power_command(action):
    return bytes([0xD1, action])


def power_result(action, status):
    return bytes([0xD2, action, status])


def privacy_switch(on):
    return bytes([0xD3, on])


def privacy_state(on, reason):
    return bytes([0xD4, on, reason])


def decode(m):
    """-> (name, fields). Raises ValueError for a message that must be refused."""
    size = {0xD0: 5, 0xD1: 2, 0xD2: 3, 0xD3: 2, 0xD4: 3}
    if not m or m[0] not in size:
        raise ValueError("unknown type")
    if len(m) < size[m[0]]:
        raise ValueError("truncated")
    if m[0] == 0xD1:
        return "PowerCommand", {"action": m[1]}
    if m[0] == 0xD2:
        return "PowerResult", {"action": m[1], "status": m[2]}
    if m[0] == 0xD3:
        return "PrivacySwitch", {"on": m[1]}
    if m[0] == 0xD4:
        return "PrivacyState", {"on": m[1], "reason": m[2]}
    n = m[4]
    if n > MAX_CARDS:
        raise ValueError("too many cards")
    if len(m) < 5 + 12 * n:
        raise ValueError("truncated")
    cards = []
    for i in range(n):
        b = m[5 + 12 * i:17 + 12 * i]
        cards.append(card(b[:6].hex(":"), str(ipaddress.IPv4Address(b[8:12])), b[6], b[7]))
    return "PowerCaps", {"actions": m[1], "flags": m[2], "privacy": m[3], "cards": cards}


def encode(name, f):
    return {"PowerCaps": lambda: power_caps(f["actions"], f["flags"], f["privacy"], f["cards"]),
            "PowerCommand": lambda: power_command(f["action"]),
            "PowerResult": lambda: power_result(f["action"], f["status"]),
            "PrivacySwitch": lambda: privacy_switch(f["on"]),
            "PrivacyState": lambda: privacy_state(f["on"], f["reason"])}[name]()


def usable_mac(mac):
    b = mac_bytes(mac)
    return any(b) and not b[0] & 1


def magic_packet(mac):
    return b"\xff" * 6 + mac_bytes(mac) * 16


def wake_plan(networks, cards):
    """The viewer's networks ("address/prefix") and the computer's cards -> what to send where."""
    out = []
    for c in cards:
        if not usable_mac(c["mac"]):
            continue
        for n in networks:
            i = ipaddress.IPv4Interface(n)
            if i.network.prefixlen > 30 or ipaddress.IPv4Address(c["ip"]) not in i.network:
                continue
            for to in (str(i.network.broadcast_address), "255.255.255.255"):
                step = {"mac": c["mac"], "from": str(i.ip), "to": to}
                if step not in out:
                    out.append(step)
    return out


WIRED = card("02:00:5e:10:20:30", "192.168.1.50", KIND_WIRED, WAKE_ON)
WIFI = card("02:00:5e:40:50:60", "192.168.1.51", KIND_WIFI, WAKE_OFF)
OFFICE = card("02:00:5e:70:80:90", "10.1.2.3", KIND_UNKNOWN, WAKE_UNKNOWN)

MESSAGES = [
    ("PowerCaps", {"actions": 0x1F, "flags": UNLOCKS, "privacy": AVAILABLE | IGNORES_LOCAL | LOCKS, "cards": [WIRED, WIFI]}),
    ("PowerCaps", {"actions": 0x1D, "flags": 0, "privacy": AVAILABLE | IGNORES_LOCAL | PARTS_SHOW | LOCKS | PASSWORD_UNKNOWN, "cards": [WIRED]}),
    ("PowerCaps", {"actions": 0x1F, "flags": UNLOCKS, "privacy": AVAILABLE | ENDS_ON_USE, "cards": [OFFICE]}),
    ("PowerCaps", {"actions": 0, "flags": 0, "privacy": 0, "cards": []}),
    ("PowerCaps", {"actions": 0xFF, "flags": 0xFF, "privacy": 0xFF, "cards": [WIRED, WIFI, OFFICE, WIRED]}),
    *[("PowerCommand", {"action": a}) for a in (LOCK, SLEEP, SIGN_OUT, RESTART, SHUT_DOWN, 200)],
    *[("PowerResult", {"action": RESTART, "status": s}) for s in (0, 1, 2, 3, 4, 200)],
    *[("PrivacySwitch", {"on": v}) for v in (0, 1, 2)],
    *[("PrivacyState", {"on": o, "reason": r}) for o, r in ((1, 0), (0, 0), (0, 1), (0, 2), (0, 3), (0, 4), (0, 5), (0, 6), (0, 7), (0, 8), (0, 200))],
]

REFUSED = [
    ("PowerCaps without its fields", b"\xd0"),
    ("PowerCaps without the number of cards", power_caps(1, 0, 0)[:4]),
    ("PowerCaps with half a card", power_caps(1, 0, 0, [WIRED])[:-1]),
    ("PowerCaps with fewer cards than it says", power_caps(1, 0, 0, [WIRED])[:4] + b"\x02" + power_caps(1, 0, 0, [WIRED])[5:]),
    ("PowerCaps with five cards", power_caps(1, 0, 0, [WIRED] * 5)),
    ("PowerCommand without an action", b"\xd1"),
    ("PowerResult without a status", b"\xd2\x03"),
    ("PrivacySwitch without a value", b"\xd3"),
    ("PrivacyState without a reason", b"\xd4\x01"),
]

PLANS = [
    ("same network", ["192.168.1.20/24"], [WIRED]),
    ("wired and Wi-Fi card", ["192.168.1.20/24"], [WIRED, WIFI]),
    ("another network", ["192.168.2.20/24"], [WIRED]),
    ("only one of the viewer's networks fits", ["192.168.2.20/24", "192.168.1.20/24"], [WIRED]),
    ("on the network by cable and by Wi-Fi", ["192.168.1.20/24", "192.168.1.21/24"], [WIRED]),
    ("only one of the cards fits", ["10.1.200.7/16"], [WIRED, OFFICE]),
    ("a small network", ["192.168.1.49/30"], [WIRED]),
    ("just outside a small network", ["192.168.1.45/30"], [WIRED]),
    ("a tunnel address is no network", ["192.168.1.50/32"], [WIRED]),
    ("a point-to-point link is none either", ["192.168.1.51/31"], [WIRED]),
    ("no networks", [], [WIRED]),
    ("no cards", ["192.168.1.20/24"], []),
    ("a card without an address of its own", ["192.168.1.20/24"], [card("00:00:00:00:00:00", "192.168.1.50")]),
    ("a group address", ["192.168.1.20/24"], [card("ff:ff:ff:ff:ff:ff", "192.168.1.50"), card("01:00:5e:00:00:01", "192.168.1.50")]),
]


def vectors_json():
    j = lambda v: json.dumps(v, ensure_ascii=True)  # noqa: E731
    rows = lambda items: ",\n".join("  " + j(x) for x in items)  # noqa: E731
    return ("{\n" + ' "comment": ' + j("Generated by tools/glide_power.py --vectors; checked by glide-selftest and cargo test "
                                       "(docs/PROTOCOL.md §12).") + ",\n"
            ' "messages": [\n' + rows({"name": n, "hex": encode(n, f).hex(), "fields": f} for n, f in MESSAGES) + "\n ],\n"
            ' "refused": [\n' + rows({"what": w, "hex": b.hex()} for w, b in REFUSED) + "\n ],\n"
            ' "packets": [\n' + rows({"mac": c["mac"], "hex": magic_packet(c["mac"]).hex()} for c in (WIRED, WIFI)) + "\n ],\n"
            ' "wake": [\n' + rows({"what": w, "networks": n, "cards": c, "send": wake_plan(n, c)} for w, n, c in PLANS) + "\n ]\n}\n")


def selftest():
    for n, f in MESSAGES:
        m = encode(n, f)
        assert decode(m) == (n, f), n
        assert decode(m + b"\x01\x02") == (n, f), f"{n}: later fields are ignored"
        for cut in range(len(m)):
            refused(m[:cut])
    for _, m in REFUSED:
        refused(m)
    assert len(magic_packet(WIRED["mac"])) == 102
    print("power, wake and privacy screen: ok")


def refused(m):
    try:
        decode(m)
    except ValueError:
        return
    raise AssertionError(f"accepted {m.hex()}")


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--vectors":
        open(sys.argv[2], "w").write(vectors_json())
    elif sys.argv[1:] == ["--selftest"]:
        selftest()
    else:
        sys.exit(__doc__)
