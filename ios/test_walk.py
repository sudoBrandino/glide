"""Exercise the simulator jobs and mock-host assertions offline from the repository root."""
import subprocess
import tempfile
from pathlib import Path

import yaml

# A lost simulator must not cancel its sibling or require the other job's files.
workflow = yaml.load(Path(".github/workflows/ios.yml").read_text(encoding="utf-8"), Loader=yaml.BaseLoader)
app = workflow["jobs"]["app"]
assert "needs" not in app and "needs" not in workflow["jobs"]["logic"]
assert app["if"] == "github.event_name != 'pull_request'"
assert app["strategy"] == {"fail-fast": "false", "matrix": {"device": ["iPhone", "iPad"]}}
for name, device in [("iPhone", "iPhone"), ("iPhone (power & privacy)", "iPhone"),
                     ("iPad", "iPad"), ("Small iPhone, largest text", "iPad")]:
    item = next(s for s in app["steps"] if s.get("name") == name)
    assert f"matrix.device == '{device}'" in item["if"]
with tempfile.TemporaryDirectory() as tmp:
    logs = Path(tmp)
    done = "files: outgoing 0x80000001 finished: done {'id': 2147483649, 'files': 2}"
    common = ["folders: <- get 2", done, "MouseButton L down", "MouseButton R down", "Key usage=0x29 down",
              "Text 'g'", "Key usage=0x2B down", "Key usage=0x14 down"]
    for device, port in [("iPad", "7420"), ("iPhone", "7520")]:
        host = logs / f"host-{port}.log"
        linux = logs / ("host-7424.log" if device == "iPad" else "host-7422.log")
        key = "Key usage=0x0A down\nKey usage=0x0A up\n"
        events = common + (["sound as Opus negotiated"] if device == "iPhone" else
                           [f"Key usage={k} down" for k in ("0x11", "0x1A", "0x36")])
        if device == "iPhone":
            (logs / "app-iphone.log").write_text("sound: playing at 48000 Hz")
            (logs / "host-7524.log").write_text("PrivacySwitch 1 PrivacySwitch 0 Key usage=0x21 down PowerCommand 0 PowerCommand 4")
            (logs / "gestures-open.sent-4").touch()

        def verify(lines, ok):
            host.write_text("\n".join(lines))
            result = subprocess.run(["bash", "ios/check-walk.sh", device, tmp], capture_output=True)
            assert result.returncode == (0 if ok else 1), (device, lines, result)

        linux.write_text(key.splitlines()[0])
        verify(events, False)
        linux.write_text(key * 2)
        verify(events, False)
        linux.write_text(key)
        verify(events, True)
        verify(events[:-1], False)
        verify(events + [common[0]], False)
        verify([line if line != done else "files: outgoing 0x80000001 finished: timeout {}" for line in events], False)
        verify(events + [done], False)
        verify(events + ["has a microphone"], False)
        if device == "iPhone":
            (logs / "gestures-open.sent-4").unlink()
            verify(events, False)
        host.unlink()
        linux.unlink()
