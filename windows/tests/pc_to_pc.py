#!/usr/bin/env python3
"""CI: one Glide for Windows controls another. Both run on this machine, over loopback: the host shares this
desktop, and the viewer

- finds it by an address without a port on 7421, while something that never answers listens on 7420;
- pairs with the six digits, and keeps the port and the system for the list of computers;
- connects again without pairing and shows this desktop, though this machine has no graphics card;
- its keys arrive in the window in front: Ctrl stays Ctrl, symbols are right.

  python pc_to_pc.py path/to/Glide.exe      (a build with --features test-hooks)
"""
import ctypes, json, os, queue, re, socket, subprocess, sys, tempfile, threading, time
from ctypes import wintypes

SAMPLE, TYPED = "one computer to the other", " hello #1 @2?!"
TITLE, COLOR = "Glide key window", (255, 0, 160)
failed = []


def check(ok, what):
    print(("ok: " if ok else "FAILED: ") + what, flush=True)
    if not ok:
        failed.append(what)
    return ok


def until(what, seconds=15):
    """What `what()` returns once that is true, or the last answer."""
    end = time.monotonic() + seconds
    while not (r := what()) and time.monotonic() < end:
        time.sleep(0.1)
    return r


class Program:
    """A process whose output is read all the time."""

    def __init__(self, name, args, **env):
        self.name, self.lines, self.q = name, [], queue.Queue()
        self.p = subprocess.Popen(args, env={**os.environ, **env}, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.reader = threading.Thread(target=self.read, daemon=True)
        self.reader.start()

    def read(self):
        for raw in self.p.stdout:
            line = raw.decode("utf-8", "replace").rstrip()
            self.lines.append(line)
            self.q.put(line)
        self.q.put(None)

    def wait_for(self, pattern, seconds=30):
        end = time.monotonic() + seconds
        while (left := end - time.monotonic()) > 0:
            try:
                line = self.q.get(timeout=left)
            except queue.Empty:
                return None
            if line is None or (m := re.search(pattern, line)):
                return line and m

    def type(self, text):
        self.p.stdin.write((text + "\n").encode())
        self.p.stdin.flush()

    def end(self, seconds=0):
        try:
            self.p.wait(seconds)
        except subprocess.TimeoutExpired:
            self.p.kill()
        self.reader.join(5)
        print(f"--- {self.name}\n  | " + "\n  | ".join(self.lines), flush=True)


def glide(name, folder, *args, **env):
    return Program(name, [sys.argv[1], *args, "--no-tailscale"], GLIDE_CONFIG_DIR=folder, GLIDE_NO_TRAY="1", **env)


def pin(folder):
    with open(os.path.join(folder, "config.json"), encoding="utf-8") as f:
        return next(iter(json.load(f).get("pinned_hosts", {}).values()), {})


def pair(folder, host):
    with socket.create_server(("127.0.0.1", 7420)):
        v = glide("viewer, first time", folder, "--viewer", "--bench", "1", "127.0.0.1")
        code = v.wait_for(r"code ([0-9 ]{6,})")
        if check(code, "the viewer finds the host by an address without a port, and shows six digits"):
            check(host.wait_for(r"Type the 6-digit code"), "the host asks for them")
            host.type(re.sub(r"\D", "", code[1]))
            v.type("y")
        v.end(30)
    check(pin(folder).get("port") == 7421, f"the port is kept with the pairing: {pin(folder).get('port')}")


def front():
    """The window that takes the keys. Says every key, and the clipboard and its text when they change."""
    import tkinter as tk
    r, said = tk.Tk(), None
    r.title(TITLE)
    r.geometry("700x400+20+20")
    r.attributes("-topmost", True)
    tk.Frame(r, bg="#%02x%02x%02x" % COLOR, height=300).pack(fill="x")
    t = tk.Text(r)
    t.pack(fill="both")
    t.insert("1.0", SAMPLE)
    t.tag_add("sel", "1.0", "end-1c")
    t.bind("<KeyPress>", lambda e: print("key", e.keysym, flush=True), add=True)
    t.focus_force()
    r.clipboard_clear()
    r.clipboard_append("nothing copied yet")

    def look():
        nonlocal said
        try:
            now = f"now {r.clipboard_get()!r} {t.get('1.0', 'end-1c')!r}"
        except tk.TclError:
            now = said  # another program has the clipboard open
        if now != said:
            print(now, flush=True)
        said = now
        r.after(100, look)
    look()
    r.mainloop()


def share_of(bmp, color):
    """How much of a picture (32 bits per pixel) is `color`."""
    px = [bmp[i:i + 3] for i in range(54, len(bmp) - 3, 4)]
    return sum(all(abs(a - b) < 24 for a, b in zip(p, reversed(color))) for p in px) / max(len(px), 1)


CTRL, SHIFT = (0x11, 0x1D), (0x10, 0x2A)
# Virtual key and scancode on the US layout.
KEYS = {"c": (0x43, 0x2E), "e": (0x45, 0x12), "h": (0x48, 0x23), "l": (0x4C, 0x26), "o": (0x4F, 0x18), "v": (0x56, 0x2F), "1": (0x31, 0x02),
        "2": (0x32, 0x03), "3": (0x33, 0x04), " ": (0x20, 0x39), "/": (0xBF, 0x35), "END": (0x23, 0x14F)}
SHIFTED = {"!": "1", "@": "2", "#": "3", "?": "/"}


def keys(folder):
    user = ctypes.WinDLL("user32")
    user.FindWindowW.restype = user.GetForegroundWindow.restype = wintypes.HWND
    user.FindWindowW.argtypes = [wintypes.LPCWSTR, wintypes.LPCWSTR]
    user.SetForegroundWindow.argtypes = [wintypes.HWND]
    user.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    window = Program("window in front", [sys.executable, "-u", os.path.abspath(__file__), "front"])
    dump = os.path.join(folder, "picture.bmp")
    v = glide("viewer, its window", folder, "--viewer", "--no-clipboard", "127.0.0.1", GLIDE_OFFSCREEN="1", GLIDE_DUMP_FRAME=dump)

    def press(*keys):
        """As messages to the viewer's window, which needn't be in front for them."""
        for down, k in [(True, k) for k in keys] + [(False, k) for k in reversed(keys)]:
            vk, scan = k
            bits = 1 | (scan & 0xFF) << 16 | (0x1000000 if scan & 0x100 else 0) | (0 if down else 0xC0000000)
            user.PostMessageW(viewer, 0x100 if down else 0x101, vk, bits - (1 << 32) if bits >> 31 else bits)
            time.sleep(0.02)

    def in_front():
        user.keybd_event(0x87, 0, 0, 0)  # F24: lets this process change the window in front
        user.keybd_event(0x87, 0, 2, 0)
        user.SetForegroundWindow(ours)
        return user.GetForegroundWindow() == ours

    def copied():
        press(CTRL, KEYS["c"])
        return any(l.startswith(f"now {SAMPLE!r}") for l in window.lines)

    try:
        if not check(v.wait_for(r"connected to .*\(\d+x\d+"), "the viewer's window connects without pairing again"):
            return
        viewer, ours = until(lambda: user.FindWindowW("GlideViewer", None)), until(lambda: user.FindWindowW(None, TITLE))
        if not check(viewer and ours and until(in_front), "the window that takes the keys is in front"):
            return
        check(until(copied), "Ctrl+C on the viewer's side copies on the host's side")
        press(KEYS["END"])
        for ch in TYPED:
            press(SHIFT, KEYS[SHIFTED[ch]]) if ch in SHIFTED else press(KEYS[ch])
        press(CTRL, KEYS["v"])
        want = repr(SAMPLE + TYPED + SAMPLE)
        check(until(lambda: any(l.endswith(want) for l in window.lines)), "a sentence with symbols arrives, and Ctrl+V pastes")
        check("key Control_L" in window.lines and not any("Win_" in l or "Super" in l for l in window.lines), "Ctrl arrives as Ctrl, not as the Windows key")
        user.PostMessageW(viewer, 0x10, 0, 0)  # WM_CLOSE
        until(lambda: v.p.poll() is not None)
        if check(os.path.exists(dump), "the viewer has a picture"):
            with open(dump, "rb") as f:
                share = share_of(f.read(), COLOR)
            check(share > 0.05, f"it shows this desktop: {share:.0%} of it has the color of the window in front")
    finally:
        v.end()
        window.end()
    check(pin(folder).get("system") == "windows", f"the system is saved for the list of computers: {pin(folder).get('system')}")


def main():
    sys.stdout.reconfigure(encoding="utf-8")
    sys.argv[1], folder = os.path.abspath(sys.argv[1]), tempfile.mkdtemp(prefix="glide-viewer-")
    host = glide("host", tempfile.mkdtemp(prefix="glide-host-"), "--host-agent", "--pair", "--bind", "127.0.0.1", "--allow-elevated")
    try:
        if check(host.wait_for(r"pairing window open"), "the host starts and is open for pairing"):
            pair(folder, host)
        if not failed:
            keys(folder)
    finally:
        host.end()
    if failed:
        sys.exit(f"{len(failed)} failed: " + "; ".join(failed))


if __name__ == "__main__":
    front() if sys.argv[1:] == ["front"] else main()
