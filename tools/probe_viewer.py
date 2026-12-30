#!/usr/bin/env python3
"""Reference viewer for testing a Glide host (docs/PROTOCOL.md): connects, runs a few steps and prints
what the host sent as JSON lines. Independent of the Rust and Swift code, like mock_host.py, whose
encoders it uses. It shows no picture.

  python3 tools/probe_viewer.py 127.0.0.1:7422 --pair --seconds 5 'wait:1 copy:hello wait:1'

Steps, separated by spaces (_ stands for a space in texts):
  wait:SECONDS  copy:TEXT  secret:TEXT  copy-png:FILE  clear  sound:on|off  key:USAGE[+USAGE...]  down:USAGE  up:USAGE  move:X,Y
  button:N (0 left, 1 right, 2 middle)  press:N  release:N  wheel:DX,DY
  tap:X,Y  finger-down:X,Y[,FINGER]  finger-move:…  finger-up:…  pen:FLAGS,X,Y,PRESSURE
  display:N (of the last list, 0 = automatic)
  screen:W,H,SCALE (this viewer's screen, in pixels and percent)  mode:N (display mode, 0 automatic ... 4 don't change)
  with --streams: open:N (display N of the last list as stream N; 0 = the main one again)  close:N
    frames (how many each stream has had)  N/move:X,Y (on stream N; the same for tap, finger-… and pen)
  with --files: send:PATH  pull (the files copied there)  paste (those it announced last)

--files takes part in file transfers. What arrives is checked and reported, not saved. --wav FILE writes the received sound. Pairing shows the code and asks whether it matches; --yes answers
for unattended tests of this viewer. The host still needs someone to confirm there.
"""
import argparse, hashlib, json, os, socket, struct, sys, threading, time, wave

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import glide_noise as gn  # noqa: E402
import glide_pads as pads  # noqa: E402
import glide_streams as gs  # noqa: E402
import mock_host as mh  # noqa: E402
from cryptography.hazmat.primitives import serialization as ser  # noqa: E402
from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey  # noqa: E402

CAP_H264, CAP_AUDIO_PCM, CAP_HOST_STATE = 1 << 2, 1 << 9, 1 << 21
VIDEO_FRAME = 0x40


def load_key(path):
    if path and os.path.exists(path):
        with open(path, "rb") as f:
            return gn.priv_from(f.read())
    key = X25519PrivateKey.generate()
    if path:
        raw = key.private_bytes(ser.Encoding.Raw, ser.PrivateFormat.Raw, ser.NoEncryption())
        with os.fdopen(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), "wb") as f:
            f.write(raw)
    return key


class Viewer:
    def __init__(self, addr, key):
        host, port = addr.rsplit(":", 1)
        self.sock = socket.create_connection((host.strip("[]"), int(port)), timeout=10)
        self.sock.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        self.key, self.lock = key, threading.Lock()

    def exact(self, n):
        buf = bytearray()
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise EOFError("the host closed the connection")
            buf += chunk
        return bytes(buf)

    def send(self, pt):
        with self.lock:
            self.sock.sendall(gn.record(self.tx, pt))

    def recv(self, max_record=32 << 20):
        (n,) = struct.unpack("<I", self.exact(4))
        if not 17 <= n <= max_record:
            raise ValueError(f"bad record length {n}")
        return self.rx.decrypt_with_ad(b"", self.exact(n))

    def handshake(self, pair, yes, name):
        pre = gn.client_preamble()
        hs = gn.HandshakeXX(True, self.key, pre)
        self.sock.sendall(pre + gn.frame(hs.write_message()))
        h = self.exact(gn.HOST_PREAMBLE_LEN)
        version, status = struct.unpack("<HH", h[4:])
        if h[:4] != gn.MAGIC_V2 or status != gn.ST_OK or version != gn.VERSION:
            raise ValueError(f"refused: version {version}, status {status}")
        (n,) = struct.unpack("<H", self.exact(2))
        if n > gn.MAX_HANDSHAKE_MSG:
            raise ValueError(f"handshake message too large ({n})")
        negotiated, flags, commit = gn.parse_msg2_payload(hs.read_message(self.exact(n)))
        if negotiated != version:
            raise ValueError("handshake version mismatch")
        n_v = os.urandom(32)
        self.sock.sendall(gn.frame(hs.write_message(gn.msg3_payload(gn.VIEWER_FLAG_PAIR_REQUEST if pair else 0, n_v, name))))
        self.tx, self.rx = hs.split()
        if not pair:
            return
        m = self.recv(gn.PAIR_REVEAL_MAX_RECORD)
        if len(m) != 33 or m[0] != gn.MSG_PAIR_REVEAL:
            raise ValueError(f"pairing refused: {m[:2].hex()} (window open: {bool(flags & gn.HOST_FLAG_PAIRING_OPEN)})")
        if gn.commitment(m[1:]) != commit:
            raise ValueError("the host's commitment doesn't match")
        print(f"code {gn.sas_text(gn.sas_code(hs.handshake_hash(), n_v, m[1:]))}", flush=True)
        ok = yes or input("Does the host show the same code? [y/N] ").strip().lower() == "y"
        self.send(bytes([gn.MSG_PAIR_CONFIRM, ok]))
        if not ok:
            raise ValueError("pairing declined locally")
        self.sock.settimeout(120)
        m = self.recv(gn.AUTH_RESULT_MAX_RECORD)
        if m != bytes([gn.MSG_AUTH_RESULT, gn.AUTH_OK]):
            raise ValueError(f"not paired: {m[:2].hex()}")


def short(b):
    return b if b is None or len(b) <= 80 else f"{b[:80]}… ({len(b)} characters)"


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("host", help="ADDRESS:PORT")
    ap.add_argument("steps", nargs="?", default="")
    ap.add_argument("--seconds", type=float, default=5, help="stay connected this long at least")
    ap.add_argument("--key", help="this viewer's key file, made if missing (default: a new key each time)")
    ap.add_argument("--pair", action="store_true")
    ap.add_argument("--yes", action="store_true")
    ap.add_argument("--no-privacy", action="store_true", help="like a viewer older than clipboard privacy")
    ap.add_argument("--files", action="store_true", help="also transfer files")
    ap.add_argument("--streams", action="store_true", help="can show several displays at once")
    ap.add_argument("--wav", help="write the received sound here")
    ap.add_argument("--cursor", action="store_true", help="also print what the host says about the cursor")
    ap.add_argument("--video", help="write the received H.264 here")
    a = ap.parse_args()
    v = Viewer(a.host, load_key(a.key))
    v.handshake(a.pair, a.yes, "probe viewer")
    caps = CAP_H264 | CAP_AUDIO_PCM | CAP_HOST_STATE | mh.CAP_CLIPBOARD | (0 if a.no_privacy else mh.CAP_CLIPBOARD_PRIVACY) | mh.CAP_DISPLAYS | mh.CAP_INPUT_EXT | pads.CAP_POINTER_INPUT | (mh.CAP_FILES | mh.CAP_FILE_CLIP if a.files else 0) | (gs.CAP_STREAMS if a.streams else 0)
    v.send(b"\x01" + struct.pack("<HIHHBB", gn.VERSION, caps, 1920, 1080, 0, 60) + gn.pstr("probe viewer"))
    v.sock.settimeout(0.2)
    t0, stop = time.monotonic(), threading.Event()
    say = lambda what, **kw: print(json.dumps({"t": round(time.monotonic() - t0, 3), "got": what, **kw}, ensure_ascii=False), flush=True)
    seen = {"video": 0, "keyframes": 0, "audio": 0, "audio_lost": 0, "audio_samples": 0, "audio_max_frame": 0}
    displays, can_open = [], threading.Event()
    streams = {}  # frames of each extra stream
    # 0 = automatic; one that isn't connected has only its id.
    place = lambda i: displays.index(i) + 1 if i in displays else i and f"id {i}"
    shapes, video = {}, open(a.video, "wb") if a.video else None
    sound = {"cfg": None, "seq": None, "pcm": bytearray(), "gaps": [], "last": None}

    # Transfers: what comes in by id, what we send, and the files announced last.
    coming, sending, clip = {}, {"id": 0, "acked": 0, "answer": None}, {"id": 0, "listed": 0}

    def on_file(m):
        kind, f = mh.file_decode(m)
        if kind == "caps":
            say("FileCaps", **f)
        elif kind == "offer":
            coming[f["id"]] = {"files": f["files"], "bytes": 0, "sha": hashlib.sha256()}
            say("FileOffer", files=[(p, n) for p, n, _ in f["files"]])
            v.send(mh.file_answer(f["id"], mh.ST_OK))
        elif kind == "chunk" and f["id"] in coming:
            c = coming[f["id"]]
            c["bytes"] += len(f["data"])
            c["sha"].update(f["data"])
            v.send(mh.file_ack(f["id"], c["bytes"]))
        elif kind == "end" and f["id"] in coming:
            c = coming[f["id"]]
            say("File", name=c["files"][f["index"]][0], intact=c["sha"].digest() == f["sha"], sha256=f["sha"].hex()[:16])
            c["sha"] = hashlib.sha256()
            if f["index"] + 1 == len(c["files"]):
                v.send(mh.file_done(f["id"], len(c["files"])))
                say("received", files=len(c["files"]), bytes=c["bytes"])
                del coming[f["id"]]
        elif kind == "answer":
            sending["answer"] = f["status"]
            say("FileAnswer", status=f["status"], detail=f["detail"])
        elif kind == "ack":
            sending["acked"] = f["bytes"]
        elif kind == "done":
            say("FileDone", files=f["files"])
        elif kind == "cancel":
            sending["answer"] = f["status"]
            coming.pop(f["id"], None)
            say("FileCancel", reason=f["status"], detail=f["detail"])
        elif kind == "pull_result":
            say("FilePullResult", status=f["status"], detail=f["detail"])
        elif kind == "clip":
            clip["id"] = f["clip"]
            say("FileClip", clip=f["clip"], items=f["items"])
        elif kind == "clip_listing":
            say("FileClipListing", clip=f["clip"], status=f["status"], detail=f["detail"], files=[(p, n) for p, n, _ in f["files"]])
            if f["status"] == mh.ST_OK:
                clip["listed"] += 1
                i = 0xC0000000 + clip["listed"]
                coming[i] = {"files": f["files"], "bytes": 0, "sha": hashlib.sha256()}
                v.send(mh.file_clip_fetch(i, f["clip"], 0))

    def send_file(path):
        with open(path, "rb") as f:
            data = f.read()
        sending.update(id=sending["id"] + 1, acked=0, answer=None)
        i = sending["id"]
        v.send(mh.file_offer(i, [(os.path.basename(path), len(data), int(os.stat(path).st_mtime * 1000))]))
        while sending["answer"] is None and not stop.wait(0.01):
            pass
        for at in range(0, len(data), mh.FILE_CHUNK_MAX):
            while at + mh.FILE_CHUNK_MAX - sending["acked"] > mh.FILE_SEND_WINDOW and sending["answer"] == mh.ST_OK and not stop.wait(0.001):
                pass
            if sending["answer"] != mh.ST_OK or stop.is_set():
                return
            v.send(mh.file_chunk(i, 0, at, data[at:at + mh.FILE_CHUNK_MAX]))
        if sending["answer"] == mh.ST_OK:
            v.send(mh.file_end(i, 0, hashlib.sha256(data).digest()))

    def on(m):
        t = m[0]
        if t == 0x02:
            say("ServerHello", w=struct.unpack_from("<H", m, len(m) - 11)[0])
        elif t == 0x03:
            w, h, _, _, _, scale = struct.unpack("<HHBBBf", m[1:12])
            say("VideoConfig", w=w, h=h, scale=round(scale, 3), frames=seen["video"])
        elif t == 0x05:
            mode, w, h, _ = struct.unpack("<BHHB", m[1:7])
            say("DisplayInfo", mode=mode, w=w, h=h, frames=seen["video"])
        elif t == 0x06:
            streamed, selected, n = struct.unpack("<IIB", m[1:10])
            at, displays[:], out = 10, [], []
            for _ in range(n):
                i, flags, x, y, w, h, _, _, hz, vendor, model, serial, size = struct.unpack("<IBii5H3IH", m[at:at + 37])
                name = m[at + 37:at + 37 + size].decode()
                at += 37 + size
                displays.append(i)
                out.append(f"{name}: {w}x{h} at {x},{y}, {hz / 100} Hz, flags {flags}, {vendor:x}/{model:x}/{serial:x}")
            say("DisplayList", streamed=place(streamed), selected=place(selected), displays=out, frames=seen["video"])
        elif t == 0x07:
            i, reason, wanted = struct.unpack("<IBI", m[1:10])
            say("DisplayChanged", display=place(i), reason=reason, requested=place(wanted), frames=seen["video"])
        elif t == 0x41 and a.cursor:
            x, y, visible = struct.unpack("<ffB", m[1:10])
            say("CursorPos", x=round(x, 4), y=round(y, 4), visible=bool(visible), frames=seen["video"])
        elif t in (0x42, 0x43) and a.cursor:
            (i,) = struct.unpack_from("<I", m, 1)
            if t == 0x42:
                shapes[i] = (*struct.unpack("<4H", m[5:13]), hashlib.sha256(m[13:]).hexdigest()[:16])
            w, h, hx, hy, sha = shapes[i]
            say("CursorShape", id=i, new=t == 0x42, w=w, h=h, hot=[hx, hy], sha256=sha, frames=seen["video"])
        elif t == 0x44:
            say("InputCaps", flags=struct.unpack_from("<I", m, 1)[0])
        elif t == gs.MSG_CAPS:
            say("StreamCaps", max_streams=gs.decode(m, True)[1]["max_streams"])
            can_open.set()
        elif t == gs.MSG_STATE:
            f = gs.decode(m, True)[1]
            say("StreamState", stream=f["stream"], open=bool(f["open"]), display=place(f["display_id"]), reason=f["reason"], frames=seen["video"])
        elif t == gs.MSG_DATA:
            gs.decode(m, True)
            s, inner = m[1], m[2:]
            if inner[0] == VIDEO_FRAME:
                streams[s] = streams.get(s, 0) + 1
            elif inner[0] == 0x03:
                w, h, _, _, _, scale = struct.unpack("<HHBBBf", inner[1:12])
                say("StreamConfig", stream=s, w=w, h=h, scale=round(scale, 3))
        elif t == 0x46:
            say("HostState", screen=m[1], access=m[2], frames=seen["video"])
        elif t == 0x47:
            say("HostType", type={1: "mac", 2: "windows", 3: "linux"}.get(m[1], "unknown"))
        elif t == 0x48:  # not the link: it holds a key
            say("AwayServer", state={0: "none", 1: "set", 2: "off"}.get(m[1], "unknown"))
        elif t == 0x51:
            f, n = struct.unpack("<II", m[1:9])
            say("ClipboardCaps", formats=f, max_bytes=n)
        elif t == 0x50:
            seq, text, png, privacy = mh.clip_decode_full(m, not a.no_privacy)
            say("Clipboard", seq=seq, text=short(text), png=png and len(png), privacy={None: None, 1: "concealed", 2: "clear"}[privacy])
        elif 0x70 <= t <= 0x7F:
            on_file(m)
        elif t == 0x60:
            c, rate, ch, n = struct.unpack("<BIBH", m[1:9])
            sound["cfg"], sound["seq"] = (c, rate, ch), None
            say("AudioConfig", codec=c, rate=rate, channels=ch, frame=n)
        elif t == 0x61:
            seq, us = struct.unpack("<IQ", m[1:13])
            rate, ch = sound["cfg"][1:]
            n = (len(m) - 13) // (2 * ch)
            seen["audio"] += 1
            seen["audio_samples"] += n
            seen["audio_max_frame"] = max(seen["audio_max_frame"], n)
            if sound["seq"] is not None:
                seen["audio_lost"] += (seq - sound["seq"] - 1) & 0xFFFFFFFF
                sound["gaps"].append(us - sound["last"])
            sound["seq"], sound["last"] = seq, us + n * 1_000_000 // rate
            sound["pcm"] += m[13:]

    # Keeps partly received records across socket timeouts.
    def receive():
        buf = bytearray()
        try:
            while not stop.is_set():
                try:
                    chunk = v.sock.recv(1 << 20)
                except TimeoutError:
                    continue
                if not chunk:
                    raise EOFError("the host closed the connection")
                buf += chunk
                while len(buf) >= 4 and len(buf) >= 4 + (n := struct.unpack_from("<I", buf)[0]):
                    m = v.rx.decrypt_with_ad(b"", bytes(buf[4:4 + n]))
                    del buf[:4 + n]
                    if m[0] == VIDEO_FRAME:
                        seen["video"] += 1
                        seen["keyframes"] += m[13] & 1
                        if video:
                            rects = 2 + 8 * struct.unpack_from("<H", m, 14)[0] if m[13] & 8 else 0
                            video.write(m[14 + rects:])
                    else:
                        on(m)
        except (EOFError, OSError) as e:
            if not stop.is_set():
                say("end", why=str(e))
                stop.set()

    th = threading.Thread(target=receive, daemon=True)  # an unknown step ends the program
    th.start()

    # As every viewer does, about once a second: the host takes a long silence for a lost viewer.
    def ping():
        while not stop.wait(1):
            try:
                v.send(b"\x30" + struct.pack("<Q", time.monotonic_ns() // 1000))
            except OSError:
                return

    threading.Thread(target=ping, daemon=True).start()
    seq = 0
    for step in a.steps.split():
        if stop.is_set():
            break
        k, _, arg = step.partition(":")
        n, _, k = k.rpartition("/")
        on_stream = lambda m, n=int(n or 0): v.send(gs.data(n, m) if n else m)
        arg_text = arg.replace("_", " ")
        if k == "wait":
            stop.wait(float(arg))
        elif k in ("copy", "secret", "copy-png", "clear"):
            seq += 1
            png = open(arg, "rb").read() if k == "copy-png" else None
            privacy = {"secret": mh.PRIVACY_CONCEALED, "clear": mh.PRIVACY_CLEAR}.get(k)
            v.send(mh.clip_encode(seq, arg_text if k in ("copy", "secret") else None, png, privacy))
        elif k == "send":
            send_file(arg)
        elif k == "pull":
            v.send(mh.file_pull())
        elif k == "paste":
            v.send(mh.file_clip_list(clip["id"]))
        elif k == "sound":
            v.send(bytes([0x62, arg == "on"]))
        elif k == "key":
            keys = [int(x, 0) for x in arg.split("+")]
            for u, down in [(u, 1) for u in keys] + [(u, 0) for u in reversed(keys)]:
                v.send(bytes([0x13]) + struct.pack("<HB", u, down))
        elif k in ("down", "up"):
            v.send(bytes([0x13]) + struct.pack("<HB", int(arg, 0), k == "down"))
        elif k == "display":
            while not displays and not stop.wait(0.05):
                pass
            v.send(bytes([0x1A]) + struct.pack("<I", displays[int(arg) - 1] if int(arg) else 0))
        elif k == "screen":
            w, h, scale = map(int, arg.split(","))
            v.send(bytes([0x15]) + struct.pack("<5H", w, h, w, h, scale))
        elif k == "mode":
            v.send(bytes([0x16, int(arg)]))
        elif k == "open":
            can_open.wait(5)
            deadline = time.monotonic() + 5
            while not displays and time.monotonic() < deadline and not stop.wait(0.05):
                pass
            v.send(gs.open_(int(arg), displays[int(arg) - 1] if int(arg) else 0, 1280, 720))
        elif k == "close":
            v.send(gs.close(int(arg)))
        elif k == "frames":
            say("frames", main=seen["video"], streams=streams)
        elif k == "move":
            on_stream(bytes([0x10]) + struct.pack("<ff", *map(float, arg.split(","))))
        elif k in ("button", "press", "release"):
            for down in {"button": (1, 0), "press": (1,), "release": (0,)}[k]:
                v.send(bytes([0x11, int(arg), down]))
        elif k in ("tap", "finger-down", "finger-move", "finger-up"):
            x, y, *n = arg.split(",")
            for phase in {"tap": (pads.DOWN, pads.UP), "finger-down": (pads.DOWN,), "finger-move": (pads.MOVED,), "finger-up": (pads.UP,)}[k]:
                on_stream(pads.touch((int(n[0]) if n else 0, phase, float(x), float(y), 0)))
                stop.wait(0.05)
        elif k == "pen":
            f, x, y, pressure = arg.split(",")
            on_stream(pads.pen(int(f), float(x), float(y), int(pressure)))
        elif k == "wheel":
            v.send(bytes([0x12]) + struct.pack("<ff", *map(float, arg.split(","))))
        else:
            sys.exit(f"unknown step {step!r}")
    stop.wait(max(0, a.seconds - (time.monotonic() - t0)))
    stop.set()
    th.join()
    v.sock.close()
    if a.wav and sound["cfg"]:
        with wave.open(a.wav, "wb") as w:
            w.setnchannels(sound["cfg"][2]), w.setsampwidth(2), w.setframerate(sound["cfg"][1])
            w.writeframes(bytes(sound["pcm"]))
    if sound["gaps"]:
        g = sorted(sound["gaps"])
        seen["audio_gap_us"] = {"min": g[0], "p50": g[len(g) // 2], "max": g[-1]}
    if a.streams:
        seen["streams"] = streams
    say("summary", **seen)


if __name__ == "__main__":
    main()
