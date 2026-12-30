"""Select a simulator and its matching runtime from the available devices."""
import json
import os
import re
import sys


def choose(devices, family):
    # Multiple runtimes can have the same iOS version. A build suffix can
    # identify a phone-only runtime, so rank only devices we can actually use.
    preferred = {"iPhone": r"iPhone \d+ Pro", "iPad": r"iPad Pro 13.*"}[family]
    candidates = []
    for runtime, models in devices.items():
        match = re.search(r"\.iOS-(\d+)-(\d+)(?:-|$)", runtime)
        if not match:
            continue
        version = tuple(map(int, match.groups()))
        for model in models:
            name = model["name"]
            if name.startswith(family + " ") and not name.startswith("iPhone Duo"):
                rank = (version, bool(re.fullmatch(preferred, name)))
                candidates.append((rank, runtime, model))
    if not candidates:
        raise SystemExit(f"No available {family} simulator for the walkthrough")
    _, runtime, model = max(candidates, key=lambda item: item[0])
    return runtime, model


def selftest():
    base = "com.apple.CoreSimulator.SimRuntime.iOS-"
    regular = base + "27-2"
    ipad = {"name": "iPad Pro 13-inch (M5)", "udid": "pad"}
    phone = {"name": "iPhone 18 Pro", "udid": "phone"}
    devices = {
        regular + "-19-4": [{"name": "iPhone Duo"}],
        base + "27-1": [ipad, phone],
        regular: [{"name": "iPad mini"}, {"name": "iPhone 17"}, phone, ipad],
        base + "27-10": [{"name": "iPhone Air"}],
    }
    assert choose(devices, "iPad") == (regular, ipad)
    assert choose(devices, "iPhone")[0] == base + "27-10"
    del devices[base + "27-10"]
    assert choose(devices, "iPhone") == (regular, phone)
    try:
        choose({regular: [phone]}, "iPad")
    except SystemExit as error:
        assert "No available iPad" in str(error)
    else:
        raise AssertionError("accepted a phone for the tablet walkthrough")


if __name__ == "__main__":
    if sys.argv[1:] == ["--selftest"]:
        selftest()
    else:
        runtime, model = choose(json.load(sys.stdin)["devices"], os.environ["DEVICE"])
        print(runtime, model["name"], file=sys.stderr)
        print("SIMULATOR=" + model["udid"])
        print("RUNTIME=" + runtime)
