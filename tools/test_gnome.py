#!/usr/bin/env python3
"""Tests Glide on a real GNOME Shell, without a screen or a graphics card: being controlled (picture,
input, clipboard, keeping GNOME awake) and the viewer's clipboard. Also shows whether a new GNOME
still has the interfaces Glide uses.

  cargo build --features linux-desktop,test-hooks --bin Glide
  python3 tools/test_gnome.py target/debug/Glide [TEST...]

Runs everything in a session of its own: nothing of yours is touched. Needs gnome-shell, dbus-daemon,
pipewire, wireplumber, wl-clipboard, python3-gi and python3-cryptography, and must not run as root in
a real session. The logs stay in the folder it prints when something fails.
"""
import glob, json, os, re, shutil, signal, socket, struct, subprocess, sys, tempfile, threading, time, traceback, wave

import gi  # noqa: F401
from gi.repository import Gio, GLib

HERE = os.path.dirname(os.path.abspath(__file__))
BUS = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>%s</type><listen>unix:path=%s</listen>%s<policy context="default"><allow send_destination="*" eavesdrop="true"/><allow own="*"/>
<allow receive_sender="*"/><allow receive_type="signal"/><allow receive_type="method_call"/><allow receive_type="method_return"/><allow receive_type="error"/>
<allow send_type="method_call"/><allow user="*"/></policy></busconfig>"""
# What GNOME's session manager is asked, as far as this needs it.
MANAGER = """<node><interface name="org.gnome.SessionManager">
<method name="Inhibit"><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="in"/><arg type="u" direction="in"/><arg type="u" direction="out"/></method>
<method name="Uninhibit"><arg type="u" direction="in"/></method>
<property name="InhibitedActions" type="u" access="read"/></interface></node>"""
# And its screen saver.
SAVER = """<node><interface name="org.gnome.ScreenSaver"><method name="GetActive"><arg type="b" direction="out"/></method>
<signal name="ActiveChanged"><arg type="b"/></signal></interface></node>"""
# The portal of another desktop, which asks somebody first.
PORTAL = "org.freedesktop.portal.Desktop"
_REQUEST = '<arg type="o" direction="in"/>%s<arg type="a{sv}" direction="in"/><arg type="o" direction="out"/>'
_NOTIFY = "".join(f'<method name="Notify{n}"><arg type="o" direction="in"/><arg type="a{{sv}}" direction="in"/>' + "".join(f'<arg type="{t}" direction="in"/>' for t in ts) + "</method>"
                  for n, ts in (("KeyboardKeycode", "iu"), ("PointerMotionAbsolute", "udd"), ("PointerButton", "iu"), ("PointerAxis", "dd"), ("PointerAxisDiscrete", "ui")))
ASKS = f"""<node><interface name="org.freedesktop.portal.RemoteDesktop"><property name="AvailableDeviceTypes" type="u" access="read"/>
<method name="CreateSession"><arg type="a{{sv}}" direction="in"/><arg type="o" direction="out"/></method>
<method name="SelectDevices">{_REQUEST % ""}</method><method name="Start">{_REQUEST % '<arg type="s" direction="in"/>'}</method>{_NOTIFY}</interface>
<interface name="org.freedesktop.portal.ScreenCast"><property name="AvailableSourceTypes" type="u" access="read"/><property name="AvailableCursorModes" type="u" access="read"/>
<method name="SelectSources">{_REQUEST % ""}</method>
<method name="OpenPipeWireRemote"><arg type="o" direction="in"/><arg type="a{{sv}}" direction="in"/><arg type="h" direction="out"/></method></interface></node>"""
IDLE = 8
# The viewer's windows, the first one first.
WINDOWS = "global.get_window_actors().map(a => a.meta_window).filter(w => w.title?.endsWith('Glide')).sort((a, b) => a.get_stable_sequence() - b.get_stable_sequence())"
# The second window may already have focus by the time GNOME asks about the first.
# Switch away from the window that requested shortcuts, regardless of current focus.
LATE = """import('resource:///org/gnome/shell/ui/inhibitShortcutsDialog.js').then(({InhibitShortcutsDialog}) => {
    const p = InhibitShortcutsDialog.prototype, init = p._init;
    const state = global.glideLate = {asked: [], end: () => {
        p._init = init;
        delete global.glideLate;
    }};
    p._init = function (window) {
        init.call(this, window);
        const open = this._dialog.open.bind(this._dialog);
        this._dialog.open = (...how) => {
            state.asked.push(window.get_stable_sequence());
            const late = () => {
                if (global.glideLate !== state)
                    return;
                const other = %s.find(w => w !== window);
                if (!other)
                    return setTimeout(late, 50);
                other.activate(global.get_current_time());
                setTimeout(() => global.glideLate === state && open(...how), 400);
            };
            late();
            return true;
        };
    };
})""" % WINDOWS
SECRET = """
import sys, gi
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, GLib, Gtk
def start(app):
    w = Gtk.ApplicationWindow(application=app, title="secrets")
    of = lambda kind, b: Gdk.ContentProvider.new_for_bytes(kind, GLib.Bytes.new(b))
    text = sys.argv[1].encode()
    all = Gdk.ContentProvider.new_union([of("text/plain;charset=utf-8", text), of("text/plain", text), of("x-kde-passwordManagerHint", b"secret")])
    def copy(*_):
        w.get_clipboard().set_content(all)
        print("copied", flush=True)
    keys = Gtk.EventControllerKey()
    keys.connect("key-pressed", copy)
    w.add_controller(keys)
    w.present()
a = Gtk.Application(application_id="t.secrets")
a.connect("activate", start)
a.run([])
"""


def wait(what, check, limit=10.0):
    end = time.monotonic() + limit
    while True:
        r = check()
        if r:
            return r
        if time.monotonic() > end:
            raise AssertionError(f"not within {limit:g} s: {what}")
        time.sleep(0.1)


class Desktop:
    """GNOME Shell with two virtual displays, in a session of its own."""

    def __init__(self, dir):
        self.dir, self.all, self.awake, self.shares, self.casts = dir, [], {}, True, []
        run = f"{dir}/run"
        for d in (run, f"{dir}/home"):
            os.mkdir(d, 0o700)
        self.env = {k: v for k, v in os.environ.items() if k in ("PATH", "LD_LIBRARY_PATH")} | {
            "HOME": f"{dir}/home", "XDG_RUNTIME_DIR": run, "LANG": "C.UTF-8", "XDG_SESSION_TYPE": "wayland",
            "XDG_CURRENT_DESKTOP": "GNOME", "GSETTINGS_BACKEND": "memory", "LIBGL_ALWAYS_SOFTWARE": "1",
            "DBUS_SYSTEM_BUS_ADDRESS": f"unix:path={run}/system", "DBUS_SESSION_BUS_ADDRESS": f"unix:path={run}/bus",
            "WAYLAND_DISPLAY": "wayland-glide", "GLIDE_CONFIG_DIR": f"{dir}/host"}
        # What the computer has installed starts when it is asked for, but not its portal: `be_portal` is one.
        os.mkdir(f"{dir}/services")
        for f in glob.glob("/usr/share/dbus-1/services/*.service"):
            if not re.match(r"org\.freedesktop\.(impl\.)?portal\.", os.path.basename(f)):
                os.symlink(f, f"{dir}/services/{os.path.basename(f)}")
        services = f"<servicedir>{dir}/services</servicedir>"
        for kind, name, more in (("system", "system", ""), ("session", "bus", services)):
            with open(f"{dir}/{name}.conf", "w") as f:
                f.write(BUS % (kind, f"{run}/{name}", more))
            self.start(name, "dbus-daemon", f"--config-file={dir}/{name}.conf", "--nofork", "--nopidfile")
            wait(f"the {kind} bus", lambda: os.path.exists(f"{run}/{name}"))
        self.start("pipewire", "pipewire")
        wait("PipeWire", lambda: os.path.exists(f"{run}/pipewire-0"))
        self.start("wireplumber", "wireplumber")
        self.start("gnome-shell", "gnome-shell", "--headless", "--unsafe-mode", "--virtual-monitor", "1280x720@60", "--virtual-monitor", "1024x768@60", "--wayland-display", "wayland-glide", "--no-x11")
        flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
        self.bus = Gio.DBusConnection.new_for_address_sync(self.env["DBUS_SESSION_BUS_ADDRESS"], flags, None, None)
        threading.Thread(target=GLib.MainLoop().run, daemon=True).start()
        self.version = wait("GNOME Shell", lambda: self.get("ShellVersion"), 40)
        self.be_session_manager()
        self.be_screen_saver()
        self.keyboard()

    def keyboard(self):
        """The computer's own: without any, no window has the focus, which wl-copy and wl-paste need."""
        name = "org.gnome.Mutter.RemoteDesktop"
        path = self.call(name, "/org/gnome/Mutter/RemoteDesktop", name, "CreateSession")[0]
        self.call(name, path, f"{name}.Session", "Start")
        self.press = lambda key: [self.call(name, path, f"{name}.Session", "NotifyKeyboardKeycode", GLib.Variant("(ub)", (key, down))) for down in (True, False)]
        self.press(42)  # Shift

    def eval(self, js):
        ok, r = self.call("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell", "Eval", GLib.Variant("(s)", (js,)))
        assert ok, r
        return r

    def allow(self):
        """Answers GNOME's question whether the viewer may take over shortcuts, once it is there."""
        count = int(self.eval("Main.modalCount"))
        assert count <= 1, f"stacked shortcut questions: {count}"
        if count:
            self.press(28)  # Enter: Allow
            time.sleep(0.5)

    def answer_questions(self, windows=None):
        """Only a focused viewer asks. While the question is open no window can copy."""
        last = None

        def asked():
            nonlocal last
            if windows is None:
                return self.eval("Main.modalCount") != "0"
            # Two mapped windows don't guarantee keyboard focus after leaving the overview.
            # Check and activate in one Shell turn so we never switch away from a question.
            count, focused, mapped = json.loads(self.eval(f"""(() => {{
                const wins = {windows};
                const focused = wins.indexOf(global.display.focus_window);
                if (Main.modalCount === 0 && focused === -1 && wins.length === 2)
                    wins[0].activate(global.get_current_time());
                return [Main.modalCount, focused, wins.length];
            }})()"""))
            if last != (count, focused, mapped):
                last = count, focused, mapped
                print(f"GNOME: {mapped} Glide windows, focus index {focused}, {count} modals", flush=True)
            assert count <= 1, f"stacked shortcut questions: {count}"
            return count == 1

        wait("GNOME's question about shortcuts", asked, 20)
        wait("the questions gone", lambda: self.allow() or self.eval("Main.modalCount") == "0")

    def start(self, name, *cmd, env=None, **kw):
        log = open(f"{self.dir}/{name}.log", "ab")
        p = subprocess.Popen(cmd, env=self.env | (env or {}), stdout=log, stderr=log, **{"stdin": subprocess.DEVNULL, **kw})
        self.all.append(p)
        return p

    def log(self, name):
        try:
            with open(f"{self.dir}/{name}.log", errors="replace") as f:
                return f.read()
        except FileNotFoundError:
            return ""

    def run(self, *cmd, limit=10):
        """What `cmd` prints, None when it fails."""
        try:
            r = subprocess.run(cmd, env=self.env, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=limit)
        except subprocess.TimeoutExpired:
            return None
        return r.stdout if r.returncode == 0 else None

    def call(self, name, path, interface, method, args=None):
        return self.bus.call_sync(name, path, interface, method, args, None, Gio.DBusCallFlags.NONE, 5000, None).unpack()

    def get(self, what):
        """A property of the shell."""
        try:
            return self.call("org.gnome.Shell", "/org/gnome/Shell", "org.freedesktop.DBus.Properties", "Get", GLib.Variant("(ss)", ("org.gnome.Shell", what)))[0]
        except GLib.Error:
            return None

    def sharing(self, on):
        """What GNOME does when it locks or goes blank: it ends all remote control and allows none.
        (Its lock screen itself needs a login manager.)"""
        self.shares = on
        self.eval(f"global.backend.get_remote_access_controller().{'uninhibit' if on else 'inhibit'}_remote_access()")
        if on:
            self.keyboard()  # it went too

    def own(self, name):
        r = self.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName", GLib.Variant("(su)", (name, 4)))
        assert r[0] == 1, f"{name} is taken"

    def no_portal(self):
        """`be_portal` is over."""
        self.call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ReleaseName", GLib.Variant("(s)", (PORTAL,)))
        while self.casts:
            try:
                self.call("org.gnome.Mutter.ScreenCast", self.casts.pop(), "org.gnome.Mutter.ScreenCast.Session", "Stop")
            except GLib.Error:
                pass  # GNOME ended it before

    def rotate(self, transform):
        """Turns the first display, as GNOME's settings do. The other one stays beside it."""
        name, path = "org.gnome.Mutter.DisplayConfig", "/org/gnome/Mutter/DisplayConfig"
        serial, monitors, logical, _ = self.call(name, path, name, "GetCurrentState")
        x, all = 0, []
        for i, (monitor, modes, _) in enumerate(sorted(monitors)):
            mode, w, h = next(m[:3] for m in modes if m[6].get("is-current"))
            turn = 0 if i else transform
            all.append((x, 0, logical[0][2], turn, not i, [(monitor[0], mode, {})]))
            x += h if turn & 1 else w
        self.call(name, path, name, "ApplyMonitorsConfig", GLib.Variant("(uua(iiduba(ssa{sv}))a{sv})", (serial, 1, all, {})))

    def forge(self, pid, path, interface, signal, args):
        """A signal from a program that isn't GNOME: to everybody, and to each connection of process `pid`."""
        bus = "org.freedesktop.DBus"
        other = Gio.DBusConnection.new_for_address_sync(self.env["DBUS_SESSION_BUS_ADDRESS"], Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)
        def pid_of(name):
            try:
                return self.call(bus, "/org/freedesktop/DBus", bus, "GetConnectionUnixProcessID", GLib.Variant("(s)", (name,)))[0]
            except GLib.Error:
                return None
        its = [n for n in self.call(bus, "/org/freedesktop/DBus", bus, "ListNames")[0] if n.startswith(":") and pid_of(n) == pid]
        assert its, "the host has no connection"
        for to in [None, *its]:
            other.emit_signal(to, path, interface, signal, args)
        other.flush_sync(None)
        other.close_sync(None)

    def be_screen_saver(self):
        self.locked = False
        self.bus.register_object("/org/gnome/ScreenSaver", Gio.DBusNodeInfo.new_for_xml(SAVER).interfaces[0],
                                 lambda *a: a[-1].return_value(GLib.Variant("(b)", (self.locked,))), None, None)
        self.own("org.gnome.ScreenSaver")

    def lock(self, on):
        """Only what GNOME says about it: see `sharing`."""
        self.locked = on
        self.bus.emit_signal(None, "/org/gnome/ScreenSaver", "org.gnome.ScreenSaver", "ActiveChanged", GLib.Variant("(b)", (on,)))

    def be_session_manager(self):
        """`awake` has who keeps GNOME from becoming idle. As in GNOME, that ends with their connection."""
        def on_call(_c, sender, _p, _i, method, args, call):
            if method == "Inhibit":
                app, _, _, what = args.unpack()
                if what & IDLE:
                    self.awake[sender] = app
                call.return_value(GLib.Variant("(u)", (1,)))
            else:
                self.awake.pop(sender, None)
                call.return_value(None)

        def on_owner(_c, _s, _p, _i, _m, args):
            name, _, now = args.unpack()
            if not now:
                self.awake.pop(name, None)

        self.bus.register_object("/org/gnome/SessionManager", Gio.DBusNodeInfo.new_for_xml(MANAGER).interfaces[0], on_call,
                                 lambda *_: GLib.Variant("u", IDLE if self.awake else 0), None)
        self.bus.signal_subscribe("org.freedesktop.DBus", "org.freedesktop.DBus", "NameOwnerChanged", None, None, Gio.DBusSignalFlags.NONE, on_owner)
        self.own("org.gnome.SessionManager")

    def be_portal(self):
        """`answer()` allows what was asked last, `end()` takes it back; `told` has the input that arrived."""
        cast = "org.gnome.Mutter.ScreenCast"
        def picture():
            # With the cursor in the picture: the other way, GNOME sends none until something changes.
            node = []
            s = self.call(cast, "/org/gnome/Mutter/ScreenCast", cast, "CreateSession", GLib.Variant("(a{sv})", ({},)))[0]
            stream = self.call(cast, s, f"{cast}.Session", "RecordMonitor", GLib.Variant("(sa{sv})", ("", {"cursor-mode": GLib.Variant("u", 1)})))[0]
            self.bus.signal_subscribe(cast, f"{cast}.Stream", "PipeWireStreamAdded", stream, None, Gio.DBusSignalFlags.NONE, lambda *a: node.append(a[-1].unpack()[0]))
            self.call(cast, s, f"{cast}.Session", "Start")
            self.casts.append(s)
            return wait("a stream", lambda: node)[0]

        self.told, self.asked, count = [], None, [0]
        base = "/org/freedesktop/portal/desktop"
        def respond(request, results):
            GLib.timeout_add(50, lambda: self.bus.emit_signal(None, request, "org.freedesktop.portal.Request", "Response", GLib.Variant("(ua{sv})", (0, results))) and False)

        def on_call(_c, _s, _p, _i, method, args, call):
            count[0] += 1
            request = f"{base}/request/t/{count[0]}"
            if method.startswith("Notify"):
                self.told.append((method[6:], *args.unpack()[2:]))
                call.return_value(None)
            elif method == "OpenPipeWireRemote":
                s = socket.socket(socket.AF_UNIX)
                s.connect(f"{self.dir}/run/pipewire-0")
                fds = Gio.UnixFDList.new()
                fds.append(s.fileno())
                call.return_value_with_unix_fd_list(GLib.Variant("(h)", (0,)), fds)
                s.close()
            else:
                call.return_value(GLib.Variant("(o)", (request,)))
                if method == "Start":
                    self.asked = (args.unpack()[0], request)
                else:
                    respond(request, {"session_handle": GLib.Variant("s", f"{base}/session/t/{count[0]}")} if method == "CreateSession" else {})

        def answer():
            streams = GLib.Variant("a(ua{sv})", [(picture(), {"size": GLib.Variant("(ii)", (1280, 720)), "position": GLib.Variant("(ii)", (0, 0))})])
            respond(self.asked[1], {"devices": GLib.Variant("u", 3), "streams": streams})

        self.answer = answer
        self.end = lambda: self.bus.emit_signal(None, self.asked[0], "org.freedesktop.portal.Session", "Closed", None)
        offers = {"AvailableDeviceTypes": 3, "AvailableSourceTypes": 1, "AvailableCursorModes": 7}
        for i in Gio.DBusNodeInfo.new_for_xml(ASKS).interfaces:
            self.bus.register_object(base, i, on_call, lambda *a: GLib.Variant("u", offers[a[-1]]), None)
        self.own(PORTAL)

    def copied(self):
        """The text on the clipboard, None = nothing."""
        return self.run("wl-paste", "-n", limit=4)

    def copy(self, text):
        # It goes on in the background once it has copied. Only then `copied`: that has a window too, which
        # takes the keyboard from the one that is about to copy.
        p = self.start("wl-copy", "wl-copy", text)
        wait(f"wl-copy done: {text}", lambda: p.poll() is not None, 20)
        assert p.returncode == 0, self.log("wl-copy")
        wait(f"on the clipboard: {text}", lambda: self.copied() == text)

    def stop(self):
        for p in reversed(self.all):
            if p.poll() is None:
                p.send_signal(signal.SIGCONT)
                p.terminate()
        for p in self.all:
            try:
                p.wait(5)
            except subprocess.TimeoutExpired:
                p.kill()


class Tests:
    def __init__(self, desktop, glide):
        self.d, self.glide, self.probes = desktop, glide, 0
        with socket.socket() as s, socket.socket() as t:
            s.bind(("127.0.0.1", 0)), t.bind(("127.0.0.1", 0))
            self.port, self.mock_port = s.getsockname()[1], t.getsockname()[1]
        self.key, self.own = f"{desktop.dir}/viewer.key", len(desktop.all)
        self.host()

    def host(self, env=None):
        paired, before = os.path.exists(self.key), self.d.log("host").count(" listening on ")
        self.h = self.d.start("host", self.glide, "--host-agent", "--no-tailscale", "--bind", "127.0.0.1", "--port", str(self.port), *([] if paired else ["--pair"]), env=env, stdin=subprocess.PIPE)
        wait("the host", lambda: self.d.log("host").count(" listening on ") > before)
        if not paired:
            p, out = self.probe("", 1, "--pair", "--yes")
            code = wait("the pairing code", lambda: re.search(r"^code ([0-9 ]+)$", out(), re.M))
            time.sleep(0.5)
            self.h.stdin.write(code[1].encode() + b"\n")
            self.h.stdin.flush()
            assert p.wait(20) == 0, out()

    def probe(self, steps, seconds, *more, first="display:0 wait:0.5"):
        """A viewer. Returns it and what it has printed so far. The steps begin with the picture."""
        self.probes += 1
        name = f"probe{self.probes}"
        p = self.d.start(name, sys.executable, "-u", f"{HERE}/probe_viewer.py", f"127.0.0.1:{self.port}", "--key", self.key, "--seconds", str(seconds), *more, f"{first} {steps}" if steps else "")
        return p, lambda: self.d.log(name)

    def connected(self, steps="", seconds=60, *more):
        p, out = self.probe(steps, seconds, *more)
        wait("the session", lambda: '"DisplayList"' in out() or p.poll() is not None)
        assert p.poll() is None, out()
        return p, out

    def end(self, p):
        p.kill()
        p.wait()

    def again(self):
        """After a failed test: ends what it left, so that the next one begins like the first."""
        for p in self.d.all[self.own:]:
            if p.poll() is None:
                self.end(p)
        if self.stopped():
            os.remove(f"{self.d.dir}/host/stopped")
        self.d.no_portal()
        self.d.rotate(0)
        self.d.lock(False)
        self.d.sharing(True) if not self.d.shares else self.d.keyboard()
        self.host()

    def refused(self):
        """A viewer that tries now is told that the computer is paused."""
        p, out = self.probe("", 1)
        p.wait(20)
        return "status 2" in out()

    def stopped(self):
        return os.path.exists(f"{self.d.dir}/host/stopped")

    # The tests.

    def test_stop_button(self):
        """GNOME's own, at the top of the screen, pressed by the viewer itself."""
        p, _ = self.connected()
        time.sleep(1)  # its place depends on what else is shown during a session
        at = json.loads(json.loads(self.d.eval("(() => { const b = Main.panel.statusArea.screenSharing; const [x, y] = b.get_transformed_position(); return JSON.stringify([b.visible, x + b.width / 2, y + b.height / 2]); })()")))
        assert at[0], "GNOME doesn't show its button"
        self.end(p)
        p, out = self.connected(f"wait:1 tap:{at[1] / 1280:.4f},{at[2] / 720:.4f}")
        try:
            wait("the session's end", lambda: p.poll() is not None or '"end"' in out(), 8)
            assert self.stopped() and self.refused() and self.refused(), self.d.log("host")[-2000:]
            self.end(self.h)
            self.host()
            assert self.refused(), "a new start of the host allowed it"
            os.remove(f"{self.d.dir}/host/stopped")
            self.d.keyboard()  # it went too
            p, out = self.connected()
            self.d.eval("Main.panel.statusArea.screenSharing._stopSharing()")
            wait("the session's end", lambda: '"end"' in out(), 8)
            assert self.refused()
            ours = "[...Main.notificationDaemon._fdoNotificationDaemon._notifications.values()].filter(n => n.title === 'Glide is stopped')"
            # GNOME keeps the one of the host that ended.
            wait("the notification", lambda: int(self.d.eval(f"{ours}.length")) >= 2)
            self.d.eval(f"{ours}.forEach(n => n.actions[0].activate())")
            wait("connections allowed again", lambda: not self.stopped())
            self.d.keyboard()
            self.end(self.connected()[0])
        finally:
            if self.stopped():
                os.remove(f"{self.d.dir}/host/stopped")

    def test_marked_text_goes_when_somebody_stops_the_sharing(self):
        p, _ = self.connected("secret:marked")
        wait("the marked text", lambda: self.d.copied() == "marked")
        self.d.eval("Main.panel.statusArea.screenSharing._stopSharing()")
        try:
            wait("the stop", self.stopped)
            wait("the marked text gone", lambda: self.d.copied() is None)
            self.end(p)
        finally:
            if self.stopped():
                os.remove(f"{self.d.dir}/host/stopped")
            self.d.keyboard()

    def test_stop_right_after_unlocking(self):
        """GNOME shares again at once, but says that it is locked until its lock screen has gone."""
        self.d.locked = True
        p, out = self.connected()
        time.sleep(1)
        self.d.lock(False)
        self.d.eval("Main.panel.statusArea.screenSharing._stopSharing()")
        try:
            wait("the stop", self.stopped)
            assert self.refused()
            self.end(p)
        finally:
            if self.stopped():
                os.remove(f"{self.d.dir}/host/stopped")
            self.d.keyboard()

    def test_only_the_button_stops_it(self):
        """Not a screen that is dark or locked, or a display that changes."""
        p, out = self.connected()
        frames = lambda: out().count('"VideoConfig"')
        for transform in (1, 0):
            n = frames()
            self.d.rotate(transform)
            wait("the picture after the display was turned", lambda: frames() > n)
        for locked in (False, True):
            if locked:
                self.d.lock(True)
            self.d.sharing(False)
            time.sleep(2)
            if locked:
                self.d.lock(False)
            self.d.sharing(True)
            time.sleep(3)
        assert p.poll() is None and '"end"' not in out() and not self.stopped(), self.d.log("host")[-2000:]
        self.end(p)

    def test_signals_of_other_programs(self):
        name, no = "org.gnome.Mutter.RemoteDesktop", GLib.Variant("()", ())
        p, out = self.connected()
        time.sleep(1)
        sessions = Gio.DBusNodeInfo.new_for_xml(self.d.call(name, "/org/gnome/Mutter/RemoteDesktop/Session", "org.freedesktop.DBus.Introspectable", "Introspect")[0]).nodes
        assert len(sessions) > 1, "Mutter has no session of Glide"
        before = self.d.log("host").count("\n")
        for s in sessions:
            self.d.forge(self.h.pid, f"/org/gnome/Mutter/RemoteDesktop/Session/{s.path}", f"{name}.Session", "Closed", no)
        time.sleep(2)
        assert '"end"' not in out() and not self.stopped(), out()
        assert "GNOME ended the screen sharing" not in "\n".join(self.d.log("host").split("\n")[before:]), self.d.log("host")[-2000:]
        self.d.lock(True)
        self.d.forge(self.h.pid, "/org/gnome/ScreenSaver", "org.gnome.ScreenSaver", "ActiveChanged", GLib.Variant("(b)", (False,)))
        self.d.copy("while locked")
        time.sleep(1.5)
        self.d.lock(False)
        self.end(p)
        assert "while locked" not in out(), out()

    def tone(self):
        with wave.open(f"{self.d.dir}/tone.wav", "wb") as w:
            w.setnchannels(1), w.setsampwidth(2), w.setframerate(48000)
            w.writeframes(b"".join(struct.pack("<h", 9000 if i // 60 % 2 else -9000) for i in range(48000 * 20)))
        self.d.start("sink", "pw-cli", "-m", "create-node", "adapter", "{ factory.name=support.null-audio-sink node.name=test media.class=Audio/Sink audio.position=[FL FR] }", stdin=subprocess.PIPE)
        time.sleep(1)
        return self.d.start("tone", "pw-play", f"{self.d.dir}/tone.wav")

    def test_another_desktops_question_comes_first(self):
        """Whatever goes in or out waits for the answer, and ends with it."""
        self.end(self.h)
        self.d.be_portal()
        self.host({"GLIDE_TEST_PORTAL": "1"})
        file, tone = f"{self.d.dir}/sent.txt", self.tone()
        with open(file, "w") as f:
            f.write("sent")
        steps = f"move:0.5,0.5 button:0 key:0x04 tap:0.3,0.3 pen:3,0.5,0.5,100 pen:0,0.5,0.5,0 send:{file} pull"
        last = lambda out: json.loads(out().strip().split("\n")[-1])
        def viewer(steps, seconds):
            return self.probe(f"{steps} wait:{seconds}", seconds, "--files", first="wait:1")
        try:
            # Nobody answers.
            p, out = viewer(steps, 3)
            p.wait(30)
            assert self.d.asked and self.d.told == [], self.d.told
            r = last(out)
            assert r["got"] == "summary" and (r["video"], r["audio"]) == (0, 0), out()
            assert re.search(r'"FileAnswer", "status": 1', out()) and re.search(r'"FilePullResult", "status": 1', out()), out()
            assert int((re.search(r'"InputCaps".*"flags": (\d+)', out()) or [0, 0])[1]) & (3 << 5) == 0, "offers touch or a pen"
            # Somebody does.
            self.d.asked = None
            p, out = viewer(f"wait:3 {steps} down:0x05", 30)
            wait("the question", lambda: self.d.asked)
            self.d.answer()
            wait("the file", lambda: '"FileDone"' in out(), 15)
            wait("the held key", lambda: ("KeyboardKeycode", 48, 1) in self.d.told)
            assert {t[0] for t in self.d.told} >= {"PointerMotionAbsolute", "PointerButton", "KeyboardKeycode"}, self.d.told
            time.sleep(1)
            self.d.end()
            n = len(self.d.told)
            wait("the session's end", lambda: '"end"' in out())
            assert all(t[-1] == 0 for t in self.d.told[n:]), self.d.told[n:]
            assert self.stopped(), "somebody here ended it"
            wait("the summary", lambda: '"summary"' in out())
            assert last(out)["video"] > 0 and last(out)["audio"] > 0, out()
            # The portal itself goes.
            os.remove(f"{self.d.dir}/host/stopped")
            self.d.asked = None
            p, out = viewer("", 20)
            wait("the question", lambda: self.d.asked)
            self.d.answer()
            wait("what was allowed", lambda: self.d.log("host").count("allowed at this computer: to watch and control") > 1)
            self.d.no_portal()
            wait("the end of what was allowed", lambda: "allowed at this computer: nothing" in self.d.log("host").split("to watch and control")[-1])
            assert not self.stopped(), "nobody stopped it"
            self.end(p)
        finally:
            self.end(tone)
            if self.stopped():
                os.remove(f"{self.d.dir}/host/stopped")
            self.end(self.h)
            self.host()

    def test_no_sound_while_locked(self):
        wav, tone = f"{self.d.dir}/sound.wav", self.tone()
        p, out = self.connected("", 14, "--wav", wav)
        begin = time.time()
        time.sleep(3)
        self.d.lock(True)
        locked = time.time()
        time.sleep(3)
        locked = time.time() - locked
        self.d.lock(False)
        p.wait(20)
        most = 2 * (time.time() - begin - locked) + 2
        self.end(tone)
        with wave.open(wav, "rb") as w:
            per, pcm = w.getframerate() * w.getnchannels() * 2 // 2, w.readframes(w.getnframes())
        loud = [max(map(abs, struct.unpack(f"<{per // 2}h", pcm[i:i + per]))) > 1000 for i in range(0, len(pcm) - per, per)]
        assert len(loud) > 8 and loud[2] and loud[-1], f"no sound in the session: {loud}"
        # Whether silence is sent or nothing: those 3 s aren't there.
        assert loud.count(True) <= most, f"sound while locked: {loud}, not over {most}"

    def test_picture_and_input(self):
        p, out = self.connected("key:0xE3 wait:2 key:0xE3 wait:1", 4)
        wait("the Super key opening the overview", lambda: self.d.get("OverviewActive"))
        wait("the Super key closing the overview", lambda: not self.d.get("OverviewActive"))
        p.wait(20)
        assert int(re.search(r'"video": (\d+)', out())[1]) > 1, out()

    def test_a_first_picture_although_nothing_moves(self):
        """Three times: each ends what GNOME did for the one before."""
        before = len(self.d.log("host"))  # another test may have ended a session before its picture
        for _ in range(3):
            p, out = self.probe("", 2.5)
            p.wait(20)
            assert int(re.search(r'"video": (\d+)', out())[1]) > 0, out() + self.d.log("host")[-1500:]
        assert "no first picture" not in self.d.log("host")[before:], self.d.log("host")[-1500:]
        name = "org.gnome.Mutter.ScreenCast"
        left = lambda: Gio.DBusNodeInfo.new_for_xml(self.d.call(name, "/org/gnome/Mutter/ScreenCast/Stream", "org.freedesktop.DBus.Introspectable", "Introspect")[0]).nodes
        wait("the streams' end", lambda: not left())

    def test_fingers(self):
        """On GNOME's own Activities button, then in the picture and on the title bar of Glide's viewer."""
        p, out = self.connected("tap:0.02,0.02 wait:2 tap:0.02,0.02", 6)
        wait("a finger opening the overview", lambda: self.d.get("OverviewActive"))
        assert int(re.search(r'"InputCaps".*"flags": (\d+)', out())[1]) & 1 << 5, out()
        wait("a finger closing the overview", lambda: not self.d.get("OverviewActive"))
        p.wait(20)
        mock, v, log = self.viewer()
        try:
            wait("the session", lambda: "sent InputCaps" in log(), 20)
            time.sleep(1.5)  # until its window is there
            self.d.allow()
            x, y, w, h = json.loads(json.loads(self.d.eval("""(() => { const r = global.get_window_actors().map(a => a.meta_window).find(w => w.title?.includes('Glide') || w.get_wm_class()?.includes('glide')).get_frame_rect(); return JSON.stringify([r.x, r.y, r.width, r.height]); })()""")))
            at = lambda dx, dy: f"{(x + dx) / 1280:.4f},{(y + dy) / 720:.4f}"
            a, b = at(w / 2, h / 2), at(w / 2 + 40, h / 2)
            # First its title bar, which isn't the other computer's: a slow window misses a new touchscreen's first finger.
            p, out = self.connected(f"tap:{at(w / 2, 17)} wait:1 finger-down:{a} wait:0.2 finger-down:{b},1 wait:0.2 finger-move:{b} wait:0.2 finger-up:{b} finger-up:{b},1 wait:2 tap:{at(w - 20, 17)}")
            # Finger, phase (0 down, 1 moved, 2 up).
            wait("the viewer's fingers", lambda: re.findall(r"\((\d+), (\d+), [^)]*\)", "".join(re.findall(r"touch \{.*", log())))[-1:] == [("1", "2")])
            seen = [c[:2] for c in re.findall(r"\((\d+), (\d+), [^)]*\)", "".join(re.findall(r"touch \{.*", log())))]
            assert [c for i, c in enumerate(seen) if c not in seen[:i]] == [("0", "0"), ("1", "0"), ("0", "1"), ("0", "2"), ("1", "2")], seen
            wait("the viewer closed by a finger", lambda: v.poll() is not None)
            self.end(p)
        finally:
            self.end(mock)
            self.end(v)

    def pointer(self):
        x, y = self.d.eval("global.get_pointer().slice(0, 2)").strip("[]").split(",")
        return int(x), int(y)

    def test_every_display_at_once(self):
        """A picture of each, the pointer on each, and one that goes on without the main one."""
        steps = ("wait:2 open:2 wait:2 frames 2/move:0.5,0.5 wait:1 move:0.5,0.5 wait:1 2/move:-0.25,0.5 wait:1 2/move:0.25,0.5 wait:1 "
                 "close:0 wait:1 frames 2/move:0.5,0.5 wait:2 frames open:0 wait:2 frames 2/tap:0.25,0.5 wait:0.5 close:2 wait:1 move:0.25,0.25 wait:1")
        got = lambda kind: [r for r in map(json.loads, (l for l in out().splitlines() if l.startswith("{"))) if r["got"] == kind]
        self.d.eval("""globalThis.touched = []; globalThis.touching = global.stage.connect('captured-event', (_, e) => {
            if (e.type() === imports.gi.Clutter.EventType.TOUCH_BEGIN) touched.push(e.get_coords().slice(-2).map(Math.round)); return false; })""")
        seen, (p, out) = [], self.connected(steps, 5, "--streams")
        while p.poll() is None:
            if not seen or seen[-1] != self.pointer():
                seen.append(self.pointer())
            time.sleep(0.05)
        assert [d.split(": ")[1].split(",")[0] for d in got("DisplayList")[0]["displays"]] == ["1280x720 at 0", "1024x768 at 1280"], out()
        want = [(1792, 384), (640, 360), (1280, 384), (1536, 384), (1792, 384), (320, 180)]
        near = lambda a, b: abs(a[0] - b[0]) <= 1 and abs(a[1] - b[1]) <= 1
        rest = iter(seen)
        assert all(any(near(s, w) for s in rest) for w in want), (seen, out())
        assert json.loads(self.d.eval("global.stage.disconnect(touching); touched")) == [[1536, 384]], "a finger on the other display"
        assert [(s["stream"], s["open"]) for s in got("StreamState")] == [(2, True), (0, False), (0, True), (2, False)], out()
        assert got("StreamConfig")[0] | {"t": 0, "scale": 0} == {"t": 0, "got": "StreamConfig", "stream": 2, "w": 1024, "h": 768, "scale": 0}, out()
        first, a, b, c = got("frames")
        assert first["main"] and first["streams"]["2"], f"a picture of each, although nothing moves: {first}"
        assert a["main"] == b["main"] < c["main"], f"the main one was closed, then opened again: {a, b, c}"
        assert 1 < a["streams"]["2"] < b["streams"]["2"], f"the other one goes on: {a, b}"

    def test_clipboard_both_ways(self):
        self.d.copy("before")
        p, out = self.connected("copy:from_the_viewer")
        wait("the viewer's text", lambda: self.d.copied() == "from the viewer")
        assert '"before"' not in out(), "sent what was copied before the session"
        self.d.copy("from the host")
        wait("the host's text", lambda: '"from the host"' in out())
        self.end(p)
        time.sleep(1)
        assert self.d.copied() == "from the host", "ordinary text stays"

    def test_marked_text_goes_with_the_session(self):
        p, _ = self.connected("secret:marked")
        wait("the marked text", lambda: self.d.copied() == "marked")
        self.end(p)
        wait("the marked text gone", lambda: self.d.copied() is None)

    def test_marked_text_goes_when_the_screen_went_blank(self):
        """GNOME ends all sharing then, and keeps a copy of its own."""
        p, _ = self.connected("secret:marked")
        wait("the marked text", lambda: self.d.copied() == "marked")
        self.d.sharing(False)
        time.sleep(1)
        self.end(p)
        time.sleep(1)
        self.d.sharing(True)
        wait("the marked text gone", lambda: self.d.copied() is None)

    def secret(self, text):
        """A password manager of this computer: a window that copies something marked as a secret, at a key.
        (Without one, GNOME can take the copy for an older one than what is there.)"""
        p = self.d.start("secret", sys.executable, "-c", SECRET, text)
        wait("the password manager in front", lambda: self.d.eval("global.display.focus_window?.title ?? ''") == '"secrets"', 20)
        self.d.press(42)  # Shift
        wait("the password manager done", lambda: "copied" in self.d.log("secret"))  # `copied` would take the keyboard from it
        wait("the password manager's text", lambda: self.d.copied() == text)
        return p

    def test_a_secret_stays_here(self):
        """Also when the program it is from ends: GNOME then offers a copy without the mark."""
        p, out = self.connected()
        mock, v, log = self.viewer()
        try:
            wait("the session", lambda: "clipboard sync negotiated" in log(), 20)
            self.d.answer_questions()
            s = self.secret("hunter2")
            time.sleep(1)
            self.end(s)
            wait("GNOME's copy", lambda: self.d.copied() == "hunter2")
            time.sleep(1.5)
            self.d.start("wl-copy", "wl-copy", "ordinary")
            wait("ordinary text", lambda: '"ordinary"' in out())
            assert "hunter2" not in out(), out()
            self.end(p)
        finally:
            self.end(mock)
            self.end(v)

    def viewer(self, *more):
        """Glide's own viewer, and a computer that it controls: returns that, the viewer and the computer's log."""
        before = len(self.d.log("mock"))
        log = lambda: self.d.log("mock")[before:]
        mock = self.d.start("mock", sys.executable, "-u", f"{HERE}/mock_host.py", "--bind", "127.0.0.1", "--port", str(self.mock_port), "--no-audio", "--pair", "60", "--pair-confirm", "yes",
                            "--key-file", f"{self.d.dir}/mock.key", "--paired-file", f"{self.d.dir}/mock.paired", *([] if "--h264" in more else ["--latency-pattern"]), *more)
        wait("the mock host", lambda: "listening" in log())
        return mock, self.d.start("viewer", self.glide, "connect", f"127.0.0.1:{self.mock_port}", env={"GLIDE_PAIR_CONFIRM": "yes", "GLIDE_CONFIG_DIR": f"{self.d.dir}/viewer"}), log

    def test_shortcuts_are_asked_for_once_connected(self):
        """GNOME's question would cover the one about pairing."""
        asked = lambda: self.d.eval("Main.modalCount") != "0"
        mock, v, log = self.viewer()
        try:
            wait("GNOME's question", lambda: "connected" in log() and asked(), 20)
            self.end(v)
            wait("the question gone", lambda: not asked())
            self.end(mock)
            v = self.d.start("viewer", self.glide, "connect", f"127.0.0.1:{self.mock_port}", env={"GLIDE_CONFIG_DIR": f"{self.d.dir}/viewer"})
            wait("the viewer's window", lambda: self.d.eval("global.display.focus_window?.get_title() ?? ''") != '""', 20)
            time.sleep(3)
            assert v.poll() is None and not asked(), "asked although nothing is connected"
        finally:
            self.end(mock)
            self.end(v)

    def test_marked_text_goes_from_a_window_in_the_background(self):
        """The viewer: GNOME gives the clipboard only to the window in front."""
        mock, v, log = self.viewer("--clip-text", "marked", "--clip-concealed")
        try:
            wait("the clipboard sent", lambda: "Clipboard -> client" in log(), 20)
            self.d.answer_questions()
            wait("the marked text", lambda: self.d.copied() == "marked", 20)
            self.overview(True)
            time.sleep(0.5)
            self.end(mock)
            wait("the marked text gone", lambda: self.d.copied() is None)
            assert v.poll() is None, "the viewer ended by itself"
        finally:
            self.end(mock)
            self.end(v)
            self.overview(False)

    def every_display(self, on):
        """Whether the viewer opens a window for each of the computer's displays."""
        os.makedirs(f"{self.d.dir}/viewer", exist_ok=True)
        path = f"{self.d.dir}/viewer/config.json"
        now = {}
        if os.path.exists(path):
            with open(path) as f:
                now = json.load(f)
        with open(path, "w") as f:
            json.dump(now | {"all_displays": {f"127.0.0.1:{self.mock_port}": True} if on else {}}, f)

    def test_one_question_about_shortcuts_at_a_time(self):
        """The viewer: the next window comes to the front while GNOME is about to ask about the one before."""
        self.every_display(True)
        self.d.eval(LATE)
        wait("questions to open late", lambda: self.d.eval("!!global.glideLate") == "true")
        mock, v, log = self.viewer("--displays", "2", "--h264", f"{HERE}/../windows/assets/h264_high_420_8.h264")
        try:
            wait("both windows", lambda: int(self.d.eval(f"{WINDOWS}.length")) == 2, 20)
            for asked in (1, 2):
                wait(f"question {asked}", lambda: self.d.eval("Main.modalCount") != "0", 20)
                time.sleep(2.5)  # for one on top of it: longer than a window waits for another's (`ASKING`)
                count, windows = json.loads(self.d.eval("[Main.modalCount, global.glideLate.asked]"))
                assert count == 1 and len(windows) == asked, f"stacked shortcut questions: {count} open, windows {windows}, expected {asked}"
                assert len(set(windows)) == asked, f"asked twice about the same window: {windows}"
                self.d.allow()
                wait("the question gone", lambda: self.d.eval("Main.modalCount") == "0" or int(self.d.eval("global.glideLate.asked.length")) > asked)
            time.sleep(1)
            assert json.loads(self.d.eval("[Main.modalCount, global.glideLate.asked.length]")) == [0, 2], "asked again"
            assert v.poll() is None, "the viewer ended by itself"
        finally:
            self.d.eval("global.glideLate.end()")
            self.end(mock)
            self.end(v)
            self.every_display(False)

    def test_the_clipboard_with_a_window_for_every_display(self):
        """The viewer: GNOME tells only the window in front, and each has a connection of its own."""
        self.every_display(True)
        mock, v, log = self.viewer("--displays", "2", "--h264", f"{HERE}/../windows/assets/h264_high_420_8.h264")
        try:
            windows = WINDOWS
            count = lambda: int(self.d.eval(f"{windows}.length"))
            got = lambda: re.findall(r"Clipboard <- client .* bytes '(.*?)'", log())
            wait("both windows", lambda: count() == 2, 20)
            self.d.answer_questions(windows)
            for i in (0, 1, 0):
                self.d.eval(f"{windows}[{i}].activate(global.get_current_time())")
                time.sleep(0.5)
                assert int(self.d.eval("Main.modalCount")) <= 1, "stacked shortcut questions"
                wait("the question gone", lambda: self.d.allow() or self.d.eval("Main.modalCount") == "0")
                self.d.copy(f"in front {i} {len(got())}")
                wait("the viewer's text", lambda: self.d.allow() or (len(got()) and got()[-1] == self.d.copied()))
            assert got() == ["in front 0 0", "in front 1 1", "in front 0 2"], "each text once"
            self.d.eval(f"{windows}[1].delete(global.get_current_time())")
            wait("one window", lambda: count() == 1)
            self.d.copy("one is closed")
            wait("the viewer's text", lambda: got()[-1] == "one is closed")
            assert v.poll() is None, "the viewer ended by itself"
        finally:
            self.end(mock)
            self.end(v)
            self.every_display(False)

    def test_a_locked_computer_sends_nothing(self):
        p, out = self.connected()
        self.d.copy("open")
        wait("the host's text", lambda: '"open"' in out())
        self.d.lock(True)
        self.d.copy("while locked")
        time.sleep(1)
        self.d.lock(False)
        time.sleep(1)
        self.d.copy("open again")
        wait("the host's text", lambda: '"open again"' in out())
        assert "while locked" not in out(), out()
        self.end(p)

    def test_a_viewer_that_was_locked_sends_nothing_either(self):
        """GNOME shows its window what was copied only after the unlocking."""
        mock, v, log = self.viewer()
        try:
            got = lambda: re.findall(r"Clipboard <- client .* bytes '(.*?)'", log())
            wait("the session", lambda: "clipboard sync negotiated" in log(), 20)
            self.d.answer_questions()
            # What was copied before its window first had the keyboard isn't sent.
            for i in range(10):
                self.d.copy(f"open {i}")
                time.sleep(1)
                if got():
                    break
            assert got(), "the viewer's text never came"
            v.send_signal(signal.SIGSTOP)
            self.d.lock(True)
            self.d.copy("while locked")
            self.d.lock(False)
            v.send_signal(signal.SIGCONT)
            time.sleep(1.5)
            self.d.copy("open again")
            wait("the viewer's text", lambda: "open again" in got())
            assert "while locked" not in got(), got()
        finally:
            self.end(mock)
            self.end(v)

    def overview(self, on):
        self.d.bus.call_sync("org.gnome.Shell", "/org/gnome/Shell", "org.freedesktop.DBus.Properties", "Set",
                             GLib.Variant("(ssv)", ("org.gnome.Shell", "OverviewActive", GLib.Variant("b", on))), None, Gio.DBusCallFlags.NONE, 5000, None)
        wait("the overview", lambda: self.d.get("OverviewActive") == on)

    def test_awake_only_during_a_session(self):
        wait("no session", lambda: not self.d.awake)
        p, _ = self.connected()
        wait("GNOME kept awake", lambda: self.d.awake)
        self.end(p)
        wait("GNOME left alone after the session", lambda: not self.d.awake)

    def test_a_silent_viewer_loses_its_session(self):
        """Its connection stays open: only the silence tells."""
        p, _ = self.connected()
        wait("GNOME kept awake", lambda: self.d.awake)
        p.send_signal(signal.SIGSTOP)
        t = time.monotonic()
        wait("the session's end", lambda: not self.d.awake, 25)
        assert time.monotonic() - t > 12, "too soon for a short hiccup"
        self.end(p)

    def test_awake_ends_with_a_killed_host(self):
        p, _ = self.connected()
        wait("GNOME kept awake", lambda: self.d.awake)
        self.h.kill()
        wait("GNOME left alone", lambda: not self.d.awake, 3)
        self.end(p)
        self.host()


def main():
    if len(sys.argv) < 2 or sys.argv[1].startswith("-"):
        sys.exit(__doc__)
    glide, only = os.path.abspath(sys.argv[1]), sys.argv[2:]
    dir = tempfile.mkdtemp(prefix="glide-gnome-")
    d, failed = Desktop.__new__(Desktop), []
    try:
        d.__init__(dir)
        print("GNOME Shell", d.version, flush=True)
        t = Tests(d, glide)
        for name in [n for n in vars(Tests) if n.startswith("test_") and (not only or any(o in n for o in only))]:
            start = time.monotonic()
            try:
                t.overview(False)  # no window has the keyboard there
                getattr(t, name)()
                r = "ok"
            except Exception as e:
                failed.append(name)
                r = f"FAILED: {e}" if isinstance(e, (AssertionError, GLib.Error)) else f"FAILED: {traceback.format_exc()}"
            print(f"{name}: {r} ({time.monotonic() - start:.0f} s)", flush=True)
            if r != "ok":
                t.again()
    except (AssertionError, GLib.Error) as e:
        failed.append("the desktop")
        print("FAILED:", e)
    finally:
        d.stop()
    if failed:
        sys.exit(f"{len(failed)} failed; the logs are in {dir}")
    shutil.rmtree(dir)


if __name__ == "__main__":
    main()
