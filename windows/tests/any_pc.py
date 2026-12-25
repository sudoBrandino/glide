#!/usr/bin/env python3
"""CI: a PC without HEVC gets a picture (docs/PROTOCOL.md §3). Runs the viewer against
tools/mock_host.py on a Windows without a graphics card and without Microsoft's HEVC add-on:

- it asks for H.264 only, and for no more than the processor decodes; the picture has the right colors;
- the next start knows what works without trying again;
- the picture comes back after the graphics device was lost (GLIDE_LOSE_DEVICE);
- a viewer that wrongly believes in HEVC (GLIDE_CLAIM_HEVC) connects again for H.264 by itself, and tries
  HEVC again when the person connects again, but not after it failed twice;
- the program ends soon after its window closes, even if the graphics driver never answers (GLIDE_STUCK_DRAWING).

  python any_pc.py path/to/Glide.exe      (a build with --features test-hooks)
"""
import json, os, re, socket, struct, subprocess, sys, tempfile, time

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..")
ASSETS = os.path.join(ROOT, "windows", "assets")
H264, HEVC = 1 << 2, 0b011
# Where the clip (ffmpeg's testsrc2, 640x360) has one color in all its pictures.
COLORS = {
    (276, 216): (255, 240, 0), (372, 204): (0, 15, 255), (456, 108): (255, 39, 255),
    (564, 108): (0, 231, 255), (96, 192): (255, 26, 0), (192, 192): (0, 216, 0),
}


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def pixel(bmp, x, y):
    """At (x, y) of the clip, which fills the window's middle in its shape."""
    w, h = struct.unpack_from("<ii", bmp, 18)
    h = abs(h)
    scale = min(w / 640, h / 360)
    px, py = int((w - 640 * scale) / 2 + (x + 0.5) * scale), int((h - 360 * scale) / 2 + (y + 0.5) * scale)
    b, g, r = bmp[54 + (py * w + px) * 4:][:3]
    return r, g, b


def session(exe, d, port, **env):
    """The viewer for ten seconds. Returns what it wrote, and (caps, width, fps) of each ClientHello."""
    dump = os.path.join(d, "picture.bmp")
    if os.path.exists(dump):
        os.remove(dump)
    # Into a file: a pipe nobody reads holds 4 KB on Windows, then the host stands still.
    log = open(os.path.join(d, "host.log"), "w+b")
    host = subprocess.Popen(
        [sys.executable, "-u", os.path.join(ROOT, "tools", "mock_host.py"), "--bind", "127.0.0.1", "--port", str(port),
         "--h264", os.path.join(ASSETS, "h264_high_420_8.h264"), "--hevc", os.path.join(ASSETS, "hevc_main_420_8.h265"), "--hevc444", "",
         "--no-audio", "--quiet-input", "--pair", "60", "--pair-confirm", "yes",
         "--key-file", os.path.join(d, "key"), "--paired-file", os.path.join(d, "paired.json")],
        stdout=log, stderr=subprocess.STDOUT, env={**os.environ, "PYTHONUTF8": "1"})
    try:
        env = {**os.environ, "GLIDE_CONFIG_DIR": d, "GLIDE_PAIR_CONFIRM": "yes", "GLIDE_OFFSCREEN": "1", "GLIDE_NO_TRAY": "1",
               "GLIDE_DUMP_FRAME": dump, "GLIDE_EXIT_AFTER": "10", **env}
        v = subprocess.run([exe, "--viewer", "--no-listen", f"127.0.0.1:{port}"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=90)
    finally:
        host.kill()
        host.wait()
        with log:
            log.seek(0)
            heard = log.read().decode("utf-8", "replace")
    said = v.stdout.decode("utf-8", "replace")
    print("  | " + (said + heard).strip().replace("\r", "").replace("\n", "\n  | "))
    hellos = [(int(c, 2), int(w), int(f)) for c, w, f in re.findall(r"ClientHello v\d+ caps=0b([01]+) view=(\d+)x\d+ mode=\d+ max_fps=(\d+)", heard)]
    decoded = re.search(r"viewer exit: decoded=(\d+)", said)
    check(hellos, "the viewer connects")
    check(decoded and int(decoded[1]) > 60, "pictures come and are decoded")
    with open(dump, "rb") as f:
        bmp = f.read()
    for at, want in COLORS.items():
        got = pixel(bmp, *at)
        check(max(abs(a - b) for a, b in zip(got, want)) <= 12, f"the color at {at} is {want} (it is {got})")
    return said, hellos


def stuck(exe, d):
    """The viewer without a host, its window closed after 5 s. The thread that draws stands still for good."""
    env = {**os.environ, "GLIDE_CONFIG_DIR": d, "GLIDE_OFFSCREEN": "1", "GLIDE_NO_TRAY": "1", "GLIDE_EXIT_AFTER": "5", "GLIDE_STUCK_DRAWING": "1"}
    start = time.monotonic()
    try:
        v = subprocess.run([exe, "--viewer", "--no-listen", f"127.0.0.1:{free_port()}"], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=40)
        code, said = v.returncode, v.stdout
    except subprocess.TimeoutExpired as e:
        code, said = "none, it never ended", e.stdout or b""
    took, said = time.monotonic() - start, said.decode("utf-8", "replace")
    print("  | " + said.strip().replace("\r", "").replace("\n", "\n  | "))
    check("drawing stands still for good" in said, "the drawing stands still")
    check(code == 0 and took < 25, f"the program ends soon after its window (after {took:.1f} s, exit code {code})")
    check("the graphics driver doesn't answer" in said, "and says why it didn't wait")


failed = []


def check(ok, what):
    print(("ok: " if ok else "FAILED: ") + what, flush=True)
    if not ok:
        failed.append(what)


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    exe, d, port = os.path.abspath(sys.argv[1]), tempfile.mkdtemp(prefix="glide-any-pc-"), free_port()

    said, hellos = session(exe, d, port)
    check(all(caps & H264 and not caps & HEVC for caps, _, _ in hellos), "it asks for H.264, not HEVC")
    check(all(w <= 1920 and fps <= 60 for _, w, fps in hellos), "it asks for what the processor decodes")
    check(re.search(r"decoders: .*, tried in", said), "it tried what works")
    with open(os.path.join(d, "decoders.json")) as f:
        check(json.load(f)["found"]["hevc"] is False, "and remembers it")

    said, _ = session(exe, d, port)
    check(re.search(r"decoders: .*, known in", said), "the next start doesn't try again")

    said, hellos = session(exe, d, port, GLIDE_LOSE_DEVICE="4")
    check(said.count("graphics device: rebuilt") == 4, "the picture comes back after the graphics device was lost")
    check(len(hellos) == 1, "in the same session: the processor decodes, so it isn't the codec's fault")

    d = tempfile.mkdtemp(prefix="glide-any-pc-")
    said, hellos = session(exe, d, port, GLIDE_CLAIM_HEVC="1", GLIDE_TEST_ACTIONS="reconnect", GLIDE_TEST_ACTIONS_MS="4000")
    asked = [bool(caps & HEVC) for caps, _, _ in hellos]
    check(asked[:2] == [True, False], "a viewer that believes in HEVC asks for it, and connects once more, for H.264")
    check(asked[2:] == [True, False], f"the person connects again: the same once more (HEVC asked for: {asked})")
    said, hellos = session(exe, d, port, GLIDE_CLAIM_HEVC="1")
    check(len(hellos) == 1 and not hellos[0][0] & HEVC, "after two failures it asks for H.264 at once")
    stuck(exe, d)
    if failed:
        sys.exit(f"{len(failed)} failed")


if __name__ == "__main__":
    main()
