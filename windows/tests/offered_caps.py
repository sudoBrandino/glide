#!/usr/bin/env python3
"""CI: runs a finished Glide.exe as the controlled PC and as the viewer, and checks what it offers on
the wire: without a configured broker, neither Windows build offers secure screens (docs/PROTOCOL.md §10).
The Windows viewer never offers it, even in the separate Secure Screens MSI. Check caps
bit 23 in the viewer's ClientHello, and any message 0xC0-0xCF from the host to a viewer that sets it.
The viewer must offer controllers, touch and pen (§11, §3.10; caps bits 26 and 28).

  python offered_caps.py path/to/Glide.exe

For a throwaway Windows machine: Glide listens on this machine only, with settings of its own.
"""
import json, os, socket, struct, subprocess, sys, tempfile, time

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "tools"))
import glide_noise as gn  # noqa: E402
import probe_viewer as pv  # noqa: E402

SECURE_SCREENS = 1 << 23
GAMEPADS, POINTER_INPUT = 1 << 26, 1 << 28
H264, HOST_STATE = 1 << 2, 1 << 21


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def config_dir(name, files):
    d = tempfile.mkdtemp(prefix=f"glide-{name}-")
    for f, content in files.items():
        with open(os.path.join(d, f), "w") as h:
            json.dump(content, h)
    return d


def glide(exe, args, config):
    log = open(os.path.join(config, "out.txt"), "wb")
    env = {**os.environ, "GLIDE_CONFIG_DIR": config}
    return subprocess.Popen([exe, *args], env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log)


def end(p, config):
    p.kill()
    p.wait()
    with open(os.path.join(config, "out.txt"), "rb") as f:
        print("  | " + f.read().decode("utf-8", "replace").strip().replace("\n", "\n  | "))


def host_answers(exe):
    """The types of the messages that the host sends to a viewer with bit 23, in 6 seconds."""
    key, port = pv.X25519PrivateKey.generate(), free_port()
    viewer = {"name": "check", "key": gn.raw_pub(key).hex(), "paired": "2026-01-01T00:00:00Z"}
    config = config_dir("host", {"host.json": {"pairedViewers": [viewer], "port": port, "bind": "127.0.0.1"}})
    p = glide(exe, ["--host-agent", "--no-tailscale"], config)
    try:
        for _ in range(60):
            try:
                v = pv.Viewer(f"127.0.0.1:{port}", key)
                break
            except OSError:
                time.sleep(0.5)
        else:
            sys.exit("the host doesn't listen")
        v.handshake(False, True, "check")
        if v.handshake_version != gn.HFS_VERSION:
            sys.exit("the packaged host did not select session revision 3")
        v.send(b"\x01" + struct.pack("<HIHHBB", gn.VERSION, H264 | HOST_STATE | SECURE_SCREENS, 1280, 720, 0, 60) + gn.pstr("check"))
        v.sock.settimeout(6)
        got, until = [], time.monotonic() + 6
        while time.monotonic() < until:
            try:
                got.append(v.recv()[0])
            except (TimeoutError, EOFError, ConnectionError):
                break
        return got
    finally:
        end(p, config)


def viewer_caps(exe):
    """The caps in the ClientHello of the viewer's window."""
    key = pv.X25519PrivateKey.generate()
    server = socket.create_server(("127.0.0.1", 0))
    target = f"127.0.0.1:{server.getsockname()[1]}"
    pin = {"key": gn.raw_pub(key).hex(), "paired": "2026-01-01T00:00:00Z"}
    config = config_dir("viewer", {"config.json": {"pinned_hosts": {target: pin}}})
    p = glide(exe, ["--viewer", target], config)
    try:
        server.settimeout(60)
        c = pv.Viewer.__new__(pv.Viewer)
        c.sock, _ = server.accept()
        c.sock.settimeout(20)
        preamble = c.exact(gn.CLIENT_PREAMBLE_LEN)
        hs = gn.host_response(key, preamble, c.exact, c.sock.sendall, lambda: (gn.ST_OK, 0), os.urandom(32))
        if hs is None or not hs.hfs or preamble != gn.client_preamble(3, 2):
            sys.exit("the packaged viewer did not offer session revisions 3/2")
        hs.read_message(gn.read_frame(c.exact))
        c.tx, c.rx = hs.split()
        hello = c.recv()
        if hello[0] != 0x01:
            sys.exit(f"the viewer's first message is {hello[0]:#x}, not ClientHello")
        return struct.unpack_from("<I", hello, 3)[0]
    finally:
        end(p, config)


def main():
    exe = os.path.abspath(sys.argv[1])
    got = host_answers(exe)
    print(f"as host: {len(got)} messages, types {sorted({hex(t) for t in got})}")
    if 0x02 not in got:
        sys.exit("no ServerHello, so this says nothing about the host")
    if any(0xC0 <= t <= 0xCF for t in got):
        sys.exit("the host offers secure screens")
    caps = viewer_caps(exe)
    print(f"as viewer: caps {caps:#010x}")
    if not caps & H264:
        sys.exit("the caps don't even have H.264, so they were read wrong")
    if caps & SECURE_SCREENS:
        sys.exit("the viewer offers secure screens (caps bit 23)")
    if not caps & GAMEPADS or not caps & POINTER_INPUT:
        sys.exit("the viewer doesn't offer controllers, touch and pen (caps bits 26 and 28)")


if __name__ == "__main__":
    main()
