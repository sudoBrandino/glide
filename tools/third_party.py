#!/usr/bin/env python3
"""Writes THIRD_PARTY_NOTICES.txt: what others made that ships in Glide's packages, and its licenses.

  python3 tools/third_party.py            write the file
  python3 tools/third_party.py --check    fail if it isn't what this would write (CI, tools/check.sh)

The Rust crates come from Cargo.lock, for each package as it is built, with the license files in the
crates themselves. Needs cargo, which downloads crates that aren't there yet; nothing is compiled.
What cargo doesn't know is listed in OTHERS below, with the texts in tools/licenses/. The tool stops
at anything new it can't place: a license that isn't in ALLOWED, a crate without a license text, a
font, a Swift package or a WiX extension that nobody listed.

Where a crate offers a choice of licenses, Glide takes the first of ALLOWED.
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUT = ROOT / "THIRD_PARTY_NOTICES.txt"
TEXTS = ROOT / "tools/licenses"
RULE = "=" * 80

WINDOWS, LINUX, MAC = "Windows", "Linux", "Mac"
# The packages, and how their program is built (tools/release.sh, packaging/linux/arch/PKGBUILD).
BUILDS = {
    WINDOWS: ["--filter-platform", "x86_64-pc-windows-gnu"],
    LINUX: ["--filter-platform", "x86_64-unknown-linux-gnu", "--features", "linux-desktop"],
}

# Licenses that go together with Glide's own (MIT) in a program that ships as a binary, the preferred
# ones first. None asks for Glide's source, or for terms of its own for the whole program. Read a
# license before adding it here. (One thing in Glide for Linux is under the LGPL: see PLASMA.)
ALLOWED = ["Apache-2.0", "MIT", "BSD-2-Clause", "BSD-3-Clause", "ISC", "Zlib", "0BSD", "Unlicense", "Unicode-3.0", "WTFPL"]

# How to tell which license a file holds.
MARKS = [
    ("GPL", r"^GNU GENERAL PUBLIC LICENSE Version"),  # (which mentions the LGPL)
    ("LGPL", r"GNU (Lesser|Library) General Public"),
    ("GPL", r"GNU (Affero )?General Public"),
    ("MPL", r"Mozilla Public License"),
    ("Unicode-3.0", r"UNICODE LICENSE V3"),
    ("WTFPL", r"DO WHAT THE FUCK YOU WANT"),
    ("Unlicense", r"This is free and unencumbered software"),
    ("Apache-2.0", r"Apache License,? Version 2\.0.*Grant of Copyright License"),
    ("Zlib", r"provided 'as-is', without any express or implied warranty"),
    ("BSD-3-Clause", r"Redistribution and use in source and binary forms.*(Neither the name|names of)"),
    ("BSD-2-Clause", r"Redistribution and use in source and binary forms"),
    ("MIT", r"Permission is hereby granted, free of charge"),
    ("HPND", r"Permission to use, copy, modify, distribute, and sell"),
    ("ISC", r"Permission to use, copy, modify,? and/or distribute.*provided that the above"),
    ("0BSD", r"Permission to use, copy, modify,? and/or distribute"),
]
# Said in aws-lc-sys about a part of it: names a license that it doesn't come under. Word for word, so
# that a change there is read again.
NOT_GPL = ("The Jitter Entropy library is dual-licensed under a BSD-style license and the GNU General Public License "
           "Version 2. Amazon expressly elects to distribute the package under the 3-Clause BSD License and NOT under "
           "GNU General Public License Version 2.")
COPYLEFT = ("LGPL", "GPL", "MPL")
LICENSE_FILE = re.compile(r"(?i)^(un)?(licen[cs]e|copying|copyright|notice)([-_.].*)?$")

# Crates whose license text isn't in the crate: from its repository. Or more than the crate says.
CRATE_TEXTS = {
    "cookie-factory": ["cookie-factory.txt"],
    "ffmpeg-sys-next": ["ffmpeg-sys-next.txt"],
    # Parts of it come from Chromium (LICENSE.chromium in its repository).
    "accesskit_consumer": ["accesskit-chromium.txt"],
}
# Files under other terms in a crate that Glide builds but doesn't use, and the module they become.
# It is an error to use that.
UNUSED = {("wayland-protocols-misc", "server-decoration.xml"): "server_decoration"}
# KDE's interface descriptions, some under the LGPL: the modules of wayland-protocols-plasma that Glide may
# use, and the files they are made from. The terms of these are in OTHERS; to use another one, read its own
# and add them there.
PLASMA = "wayland-protocols-plasma"
PLASMA_USED = {"fake_input": "fake-input.xml", "screencast": "zkde-screencast-unstable-v1.xml", "output_order": "kde-output-order-v1.xml"}

# Folders of a crate that are only built with one of its features, which Glide doesn't turn on: a system
# library's source.
NOT_BUILT = {("libdbus-sys", "vendor"): "vendored"}

# What cargo doesn't know: (name, license, where it is from, packages, texts).
OTHERS = [
    ("mlkem-native 2.1.0", "MIT", "https://github.com/pq-code-package/mlkem-native/tree/v2.1.0",
     [MAC], ["ios/Glide/mlkem-native-LICENSE.txt"]),
    ("mldsa-native 2.1.0", "MIT", "https://github.com/pq-code-package/mldsa-native/tree/v2.1.0",
     [WINDOWS, LINUX, MAC], ["ios/Glide/mldsa-native-LICENSE.txt"]),
    # With the crates it is built from: addr2line, adler2, cfg-if, compiler_builtins, foldhash, gimli,
    # hashbrown, libc, memchr, miniz_oxide, object, rustc-demangle. All but these texts: Apache-2.0.
    ("Rust's standard library", "Apache-2.0, MIT and Unicode-3.0", "https://github.com/rust-lang/rust",
     [WINDOWS, LINUX], ["Apache-2.0.txt", "rust-compiler-builtins.txt", "rust-libm.txt", "crate:memchr", "crate:unicode-ident"]),
    ("MinGW-w64 runtime and winpthreads", "ZPL-2.1, MIT, BSD-3-Clause and others", "https://www.mingw-w64.org",
     [WINDOWS], ["mingw-w64-runtime.txt", "winpthreads.txt"]),
    ("WiX Toolset 5 (in the .msi: the firewall rules)", "MS-RL", "https://github.com/wixtoolset/wix/tree/v5.0.2",
     [WINDOWS], ["wix.txt"]),
    ("Windows Terminal (how letters are blended)", "MIT", "https://github.com/microsoft/terminal", [WINDOWS, LINUX], ["windows-terminal.txt"]),
    ("PipeWire (functions in its header files)", "MIT", "https://gitlab.freedesktop.org/pipewire/pipewire", [LINUX], ["pipewire.txt"]),
    # The LGPL asks that its text comes along, and that who has the program can build it with a changed
    # library: Glide's source is open.
    ("KDE's Wayland protocols (fake input, screen casting, output order)", "LGPL-2.1-or-later and MIT-CMU",
     "https://invent.kde.org/libraries/plasma-wayland-protocols", [LINUX], ["kde-protocols.txt", "LGPL-2.1.txt"]),
    ("Inter (font)", "OFL-1.1", "https://github.com/rsms/inter", [WINDOWS, LINUX], ["brand/fonts/Inter-OFL.txt"]),
    ("JetBrains Mono (font)", "OFL-1.1", "https://github.com/JetBrains/JetBrainsMono", [WINDOWS, LINUX], ["brand/fonts/JetBrainsMono-OFL.txt"]),
    ("Plus Jakarta Sans (font)", "OFL-1.1", "https://github.com/tokotype/PlusJakartaSans", [WINDOWS, LINUX], ["brand/fonts/PlusJakartaSans-OFL.txt"]),
]
FONTS = {"Inter", "JetBrainsMono", "PlusJakartaSans"}
WIX_PACKAGES = {"wix", "wixtoolset.firewall.wixext"}


class Problem(Exception):
    pass


def choose(expression):
    """The licenses to follow, of an SPDX expression: `A AND (B OR C)`."""
    tokens = re.findall(r"\(|\)|[^\s()]+", expression.replace("/", " OR "))

    def any_of():
        options = [all_of()]
        while tokens and tokens[0] == "OR":
            tokens.pop(0)
            options.append(all_of())
        good = [o for o in options if all(x in ALLOWED for x in o)]
        if not good:
            raise Problem(f"license {expression!r}: not in ALLOWED (tools/third_party.py)")
        return min(good, key=lambda o: [len(o), *map(ALLOWED.index, o)])

    def all_of():
        out = one()
        while tokens and tokens[0] == "AND":
            tokens.pop(0)
            out = out + [x for x in one() if x not in out]
        return out

    def one():
        t = tokens.pop(0)
        if t == "(":
            out = any_of()
            tokens.pop(0)
            return out
        if tokens and tokens[0] == "WITH":
            tokens.pop(0)
            t += " WITH " + tokens.pop(0)
        return [t]

    return any_of()


def kind(text):
    flat = " ".join(text.split()).replace(NOT_GPL, "")
    return next((k for k, mark in MARKS if re.search(mark, flat)), None)


def holds(text, names):
    """Which of these licenses a file holds: some hold several."""
    flat = " ".join(text.split())
    return {k for k, mark in MARKS if k in names and re.search(mark, flat)}


def read(path):
    text = path.read_bytes().decode("utf-8-sig").replace("\r\n", "\n").replace("\f", "\n")
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n")


def crates():
    """{(name, version): (cargo's description, [packages])}, without Glide itself."""
    found = {}
    for package, options in BUILDS.items():
        cmd = ["cargo", "metadata", "--locked", "--format-version", "1", "--manifest-path", str(ROOT / "windows/Cargo.toml"), *options]
        run = subprocess.run(cmd, stdout=subprocess.PIPE, check=False)
        if run.returncode:
            raise Problem("cargo metadata failed")
        meta = json.loads(run.stdout)
        about = {p["id"]: p for p in meta["packages"]}
        features = {n["id"]: n["features"] for n in meta["resolve"]["nodes"]}
        needs = {n["id"]: [d["pkg"] for d in n["deps"] if any(k["kind"] is None for k in d["dep_kinds"])] for n in meta["resolve"]["nodes"]}
        todo, seen = [meta["resolve"]["root"]], set()
        while todo:
            i = todo.pop()
            if i not in seen:
                seen.add(i)
                todo += needs[i]
        for i in seen - {meta["resolve"]["root"]}:
            p = about[i]
            of = found.setdefault((p["name"], p["version"]), ({**p, "on": set()}, []))
            of[0]["on"].update(features[i])
            of[1].append(package)
    return found


def crate_texts(p):
    """The license texts to pass on with a crate."""
    name, folder = p["name"], Path(p["manifest_path"]).parent
    if not p["license"]:
        raise Problem(f"{name}: no license in its Cargo.toml")
    chosen = choose(p["license"])
    named = set(re.findall(r"[A-Za-z0-9.-]+", p["license"]))
    texts, have = [], set()
    for f in sorted(folder.rglob("*")):
        rel = f.relative_to(folder)
        if not f.is_file() or rel.parts[0] in ("tests", "benches", "examples", "target"):
            continue
        feature = NOT_BUILT.get((name, rel.parts[0]))
        if feature and feature not in p["on"]:
            continue
        if name == PLASMA and rel.parts[0] == "plasma-wayland-protocols":
            continue  # see plasma()
        if f.suffix == ".xml":
            # Wayland protocols, from which the crate makes its code: the terms are in each file.
            m = re.search(r"<copyright>(.*?)</copyright>", f.read_text(encoding="utf-8"), re.S)
            if not m:
                continue
            text = "\n".join(line.strip() for line in m.group(1).strip().split("\n"))
            if kind(text) not in ("MIT", "HPND"):
                module = UNUSED.get((name, f.name))
                used = module and [s for s in (ROOT / "windows/src").rglob("*.rs") if module in s.read_text(encoding="utf-8")]
                if not module or used:
                    raise Problem(f"{name}: {rel} is under other terms ({kind(text)}) and may be used in {used}")
                continue
            texts.append(text)
        elif LICENSE_FILE.match(f.name) and f.suffix not in (".rs", ".html"):
            text = read(f)
            k = kind(text)
            if k in COPYLEFT:
                if not any(n.startswith(k) for n in named):
                    raise Problem(f"{name}: {rel} is under other terms ({k}) than the crate says")
            # Besides the license that Glide took, what the crate doesn't offer as a choice: more
            # terms, or a NOTICE. Not a file that only points to the others.
            elif k in chosen or (k not in named if k else re.search(r"(?i)copyright", text)):
                have |= {k} | holds(text, chosen)
                texts.append(text)
    for t in CRATE_TEXTS.get(name, []):
        texts.append(read(TEXTS / t))
        have.add(kind(texts[-1]))
    if "Apache-2.0" in chosen and "Apache-2.0" not in have:
        texts.append(read(TEXTS / "Apache-2.0.txt"))
        have.add("Apache-2.0")
    if missing := [x for x in chosen if x not in have]:
        raise Problem(f"{name} {p['version']}: no text of {missing} in the crate; add it to CRATE_TEXTS")
    return chosen, texts


def plasma(p):
    """Stops when Glide uses more of KDE's protocols than OTHERS names, or when their terms change."""
    for s in sorted((ROOT / "windows").rglob("src/**/*.rs")):
        for module in re.findall(r"wayland_protocols_plasma\s*(?:::\s*(\w+))?", s.read_text(encoding="utf-8")):
            if module not in PLASMA_USED:
                raise Problem(f"{s.relative_to(ROOT)}: {PLASMA}'s module {module or '?'} isn't in PLASMA_USED")
    folder, told = Path(p["manifest_path"]).parent, read(TEXTS / "kde-protocols.txt")
    made = (folder / "src/lib.rs").read_text(encoding="utf-8")
    for module, name in PLASMA_USED.items():
        if not re.search(rf"pub mod {module} \{{[^}}]*/{re.escape(name)}\"", made):
            raise Problem(f"{PLASMA}: {module} isn't made from {name}")
        terms = re.search(r"<copyright>(.*?)</copyright>", (folder / "plasma-wayland-protocols/src/protocols" / name).read_text(encoding="utf-8"), re.S)
        lines = [x.split(":", 1)[-1].strip() for x in terms.group(1).split("\n") if "SPDX-" in x] if terms else []
        if len(lines) < 2 or not re.search(rf"{re.escape(name)}\s+Copyright " + r"\s+".join(map(re.escape, lines)), told):
            raise Problem(f"{PLASMA}: the terms of {name} aren't those in tools/licenses/kde-protocols.txt")


def split(text):
    """A text's copyright lines and the rest, which many share."""
    lines = text.split("\n")
    if kind(text) == "Apache-2.0" and re.match(r"\s*Apache License", text):
        # One copy for all, whatever the line breaks; and the names that some fill in at the end.
        # (A choice of "WITH LLVM-exception" is left out: Glide takes the plain license.)
        apache = read(TEXTS / "Apache-2.0.txt")
        words = [re.findall(r"\w+", x.split("END OF TERMS")[0].lower()) for x in (text, apache)]
        if len(set(words[0]) ^ set(words[1])) > 8 or abs(len(words[0]) - len(words[1])) > 40:
            raise Problem("a changed Apache License: read it")
        return [line.strip() for line in lines if re.match(r"\s*Copyright (\(c\) )?\d{4}", line)], apache
    is_copyright = re.compile(r"(?i)^\s*(copyright\b|\(c\)|©)")
    if kind(text) not in ("MIT", "HPND", "BSD-2-Clause", "BSD-3-Clause"):
        return [], text
    end = next((i for i, line in enumerate(lines) if re.search(r"Permission |Redistribution ", line)), 0)
    if any(line.strip() and not is_copyright.match(line) and not re.match(r"(?i)^\s*(the )?(MIT|BSD).*licen[cs]e.*$", line) for line in lines[:end]):
        return [], text
    return [line.strip() for line in lines[:end] if is_copyright.match(line)], "\n".join(lines[end:])


def assets():
    """Stops at what was added without a word here."""
    for f in (ROOT / "windows/assets").rglob("*"):
        if f.suffix in (".ttf", ".otf", ".woff2") and f.name.split("-")[0] not in FONTS:
            raise Problem(f"{f.relative_to(ROOT)}: a font that isn't in OTHERS")
    if re.search(r"\.package\(|\.binaryTarget\(", (ROOT / "mac/Package.swift").read_text()):
        raise Problem("mac/Package.swift: a package that isn't in OTHERS")
    for line in (ROOT / "packaging/windows/wix/packages.sha512").read_text().split("\n"):
        m = re.match(r"[0-9a-f]{128}\s+(\S+?)\.\d+\.\d+\.\d+\.nupkg$", line)
        if m and m.group(1) not in WIX_PACKAGES:
            raise Problem(f"packages.sha512: {m.group(1)} isn't in OTHERS")


def build():
    assets()
    found = crates()
    rows, bodies = [], {}

    def add(who, text):
        rights, body = split(text)
        key = re.sub(r"[\s*]+", " ", body).strip().strip("\"").replace("``", '"').replace("''", '"')
        entry = bodies.setdefault(key, (body.strip("\n"), [], []))
        entry[1].extend(x for x in [who] if x not in entry[1])
        entry[2].extend(x for x in rights if x not in entry[2])

    for name, license, url, packages, texts in OTHERS:
        rows.append((name, "", license, packages, url))
        for t in texts:
            if t.startswith("crate:"):
                p = next(p for (n, _), (p, _) in sorted(found.items()) if n == t[6:])
                for text in crate_texts(p)[1]:
                    add(name, text)
            else:
                add(name, read((ROOT if "/" in t else TEXTS) / t))
    for (name, version), (p, packages) in sorted(found.items()):
        if name == PLASMA:
            plasma(p)
        chosen, texts = crate_texts(p)
        rows.append((name, version, " and ".join(chosen), packages, p["repository"] or f"https://crates.io/crates/{name}"))
        for text in texts:
            add(name, text)

    out = [
        "Glide: licenses",
        "",
        "Glide is open source, under the MIT License:",
        "",
        read(ROOT / "LICENSE"),
        "",
        RULE,
        "",
        "Glide's packages also contain the work of others, listed here with the licenses it comes under.",
        "",
        "This file is made by tools/third_party.py. The Rust libraries include those that only help to",
        "build Glide's code. Glide for Linux uses FFmpeg, PipeWire and xkbcommon from your system.",
        "",
    ]
    for package in (*BUILDS, MAC):
        out += [RULE, "", f"In Glide for {package}", ""]
        for name, version, license, packages, url in rows:
            if package in packages:
                out += [f"  {name} {version}".rstrip() + f": {license}", f"    {url}"]
        out.append("")
    out += [RULE, "", "The license texts"]
    # Those that most share come first.
    for body, who, rights in sorted(bodies.values(), key=lambda b: (-len(b[1]), b[1])):
        out += ["", RULE, "", *wrap("For " + ", ".join(who) + ":"), ""]
        out += [*rights, ""] if rights else []
        out.append(body)
    return "\n".join(out) + "\n"


def wrap(text, width=98):
    lines, line = [], ""
    for word in text.split(" "):
        if line and len(line) + 1 + len(word) > width:
            lines.append(line)
            line = word
        else:
            line = f"{line} {word}".strip()
    return [*lines, line]


def main():
    if sys.argv[1:] not in ([], ["--check"]):
        sys.exit(__doc__)
    try:
        text = build()
    except Problem as e:
        sys.exit(f"third_party.py: {e}")
    if sys.argv[1:]:
        now = OUT.read_text(encoding="utf-8") if OUT.exists() else ""
        if now != text:
            new, old = set(text.split("\n")), set(now.split("\n"))
            for line in [f"+ {x}" for x in text.split("\n") if x not in old][:20] + [f"- {x}" for x in now.split("\n") if x not in new][:20]:
                print(line, file=sys.stderr)
            sys.exit("THIRD_PARTY_NOTICES.txt isn't up to date: run python3 tools/third_party.py and commit it")
        print("THIRD_PARTY_NOTICES.txt is up to date")
    else:
        OUT.write_text(text, encoding="utf-8", newline="\n")
        print(f"wrote {OUT.relative_to(ROOT)}, {len(text.encode()) // 1024} KB")


if __name__ == "__main__":
    main()
