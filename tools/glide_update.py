#!/usr/bin/env python3
"""The signed list of a release's downloads (docs/design/UPDATES.md, "The signed list"): makes it, puts
the signature in, checks it, and is the reference for what the apps decide about one.

  glide_update.py release vX.Y.Z --1password           all of it, on the maintainer's own computer, with the keys in 1Password
  glide_update.py release vX.Y.Z --key current.pem     the same, with the key in a file
  glide_update.py publish vX.Y.Z                       looks at the whole draft once more and publishes it (needs no key)
  glide_update.py fetch vX.Y.Z --dir OUT [--keys public.txt]    only the checks, the downloads and OUT/list.json
  glide_update.py make --dir DIST --changelog CHANGELOG.md [--number N] [--date D] VERSION > list.json
  glide_update.py to-sign list.json > message          what the key signs
  glide_update.py wrap list.json signature > glide-update.txt
  glide_update.py check --dir DIST --keys packaging/update-keys.txt VERSION glide-update.txt [glide-update-2.txt]
  glide_update.py keys packaging/update-keys.txt [public.txt]   are there two different keys, and are they those?
  glide_update.py new-keys --1password [--dir OUT]     makes the ML-DSA-65 keys that are missing and shows the public files (not in use yet)
  glide_update.py new-keys --1password --rehearse      tries 1Password out with one worthless item
  glide_update.py hand-over vX.Y.Z --sum SUM --dir OUT, programs --dir OUT, program --keys FILE GLIDE    for update-check.yml and CI
  glide_update.py --vectors docs/update-vectors.json   test vectors for the apps (needs cryptography and OpenSSL 3.5+)
  glide_update.py --selftest

Only the last two need a Python package. Signatures are the openssl program's work, so that the release
job runs nothing from others. This file needs no other one of the repository: a copy of it can be kept
next to the key (docs/RELEASING.md, "The update key").
"""
import argparse, base64, contextlib, datetime, hashlib, json, math, os, re, struct, subprocess, sys, tempfile, time, zipfile, zlib

MAGIC = "glide-update-v1"
FILE_NAME = "glide-update.txt"
MAX_LIST = 64 * 1024
MAX_FILES = 8
MAX_CONTENTS = 16
MAX_NOTES = 40
MAX_NOTE = 300
MAX_DOWNLOAD = 200 << 20
MAX_AGE = 366 * 86400  # "nothing newer" from an older list doesn't count
MAX_AHEAD = 2 * 86400  # a list signed later than this from now isn't used
# Every download an app knows. "macos-arm64" is a Mac download for Apple silicon alone: no release has one since
# 1.0, but the apps would take it, so that a later version could be offered as one.
NAMES = {s: f"Glide-{{}}-{s}.zip" for s in ("macos-universal", "macos-arm64", "windows-x64")}
RELEASED = ("macos-universal", "windows-x64")  # what a release has, and so its list
VERSION = re.compile(r"(0|[1-9][0-9]{0,5})\.(0|[1-9][0-9]{0,5})\.(0|[1-9][0-9]{0,5})")
MEMBER = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,63}")
HASH = re.compile(r"[0-9a-f]{64}")
KINDS = {"Added": "new", "Changed": "changed", "Fixed": "fixed", "Security": "fixed", "Removed": "changed", "Deprecated": "changed"}


class Refused(Exception):
    """Why a list isn't used: "signature", "format", "old" or "future"."""


def version_key(s):
    """1.2.3, or 1.2.3-rc.1 (before 1.2.3). None: not a version."""
    base, _, pre = s.partition("-")
    m = VERSION.fullmatch(base)
    if not m or (("-" in s) and not re.fullmatch(r"[0-9A-Za-z.-]+", pre)):
        return None
    parts = [(0, int(p), "") if p.isdigit() else (1, 0, p) for p in pre.split(".")] if pre else []
    return tuple(int(g) for g in m.groups()), pre == "", parts


# --- making one ----------------------------------------------------------------------------------

def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        while b := f.read(1 << 20):
            h.update(b)
    return h.hexdigest()


def plain(text):
    """Markdown as plain text."""
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"\s*\((?:#\d+(?:,\s*)?)+\)", "", text)
    text = text.replace("**", "").replace("`", "")
    text = re.sub(r"(?<!\w)[*_]([^*_]+)[*_](?!\w)", r"\1", text)
    return re.sub(r"\s+", " ", text).strip()


def first_sentence(text):
    m = re.search(r"[.!?](?=\s+[^a-z\s])", text)
    text = text[:m.end()] if m else text
    return text if len(text) <= MAX_NOTE else text[:MAX_NOTE - 1].rstrip() + "…"


def changelog_notes(changelog, version):
    """What changed, for people: the bullets under "### In short", else the first sentence of each entry."""
    m = re.search(r"^## \[" + re.escape(version) + r"\][^\n]*\n(.*?)(?=^## |\Z)", changelog, re.M | re.S)
    if not m:
        raise SystemExit(f"error: CHANGELOG.md has no section for {version}")
    parts = re.split(r"^### +(.+?) *$", m.group(1), flags=re.M)
    sections = list(zip(parts[1::2], parts[2::2]))
    short = [s for s in sections if s[0].lower() == "in short"]
    out = []
    for head, body in short or sections:
        for item in re.findall(r"^- +(.*?)(?=^- |^\S|\Z)", body, re.M | re.S):
            text = first_sentence(plain(item))
            if text:
                out.append({"kind": KINDS.get(head, "changed"), "text": text})
    return out[:MAX_NOTES]


def make(directory, changelog, version, number, date):
    if not VERSION.fullmatch(version):
        raise SystemExit(f"error: {version} is not a release version (X.Y.Z)")
    files = []
    for system in RELEASED:
        name = NAMES[system]
        path = os.path.join(directory, name.format(version))
        f = {"for": system, "name": name.format(version), "size": os.path.getsize(path), "sha256": sha256_file(path)}
        if system == "windows-x64":
            # Windows files have no signature of their own: each one is named here.
            with zipfile.ZipFile(path) as z:
                f["contents"] = [{"name": i.filename, "size": i.file_size, "sha256": hashlib.sha256(z.read(i)).hexdigest()}
                                 for i in sorted(z.infolist(), key=lambda i: i.filename)]
        else:
            with open(path, "rb") as b:
                wrong = mac_zip(b.read())
            if wrong:
                raise SystemExit(f"error: Macs would not unpack {f['name']}: {wrong}")
        files.append(f)
    out = {"type": "glide-update", "version": version, "date": date, "number": number, "files": files,
           "notes": changelog_notes(changelog, version)}
    data = (json.dumps(out, ensure_ascii=False, indent=1) + "\n").encode()
    parse(data)  # what the apps would refuse isn't signed
    return data


def message(payload):
    return MAGIC.encode() + b"\n" + payload


def wrap(payload, signature):
    if len(signature) != 64:
        raise SystemExit("error: an Ed25519 signature has 64 bytes")
    out = MAGIC.encode() + b" " + base64.b64encode(signature) + b"\n" + payload
    if len(out) > MAX_LIST:
        raise SystemExit("error: the list is too long for the apps")
    return out


# --- what the apps do with one -------------------------------------------------------------------

def parse(payload):
    """The list in a payload whose signature is right. Raises Refused("format")."""
    def need(ok):
        if not ok:
            raise Refused("format")

    def whole(v, low, high):
        return type(v) is int and low <= v <= high

    def unique(pairs):
        obj = dict(pairs)
        need(len(obj) == len(pairs))
        return obj

    def valid(value, depth=0):
        # Even fields this version doesn't use have to be readable by both apps.
        need(depth <= 64)
        if isinstance(value, dict):
            for key, child in value.items():
                key.encode("utf-8")
                valid(child, depth + 1)
        elif isinstance(value, list):
            for child in value:
                valid(child, depth + 1)
        elif isinstance(value, str):
            value.encode("utf-8")  # no unpaired surrogate, even in an escape
        elif type(value) in (float, int):
            need(math.isfinite(value))

    try:
        o = json.loads(payload.decode("utf-8"), object_pairs_hook=unique)
        valid(o)
    except (ValueError, OverflowError, RecursionError):
        raise Refused("format") from None
    need(isinstance(o, dict) and o.get("type") == "glide-update")
    version, date = o.get("version"), o.get("date")
    need(isinstance(version, str) and VERSION.fullmatch(version))
    need(isinstance(date, str) and re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}", date))
    need(whole(o.get("number"), 1, 2 ** 53))
    files, seen = o.get("files"), {}
    need(isinstance(files, list) and 1 <= len(files) <= MAX_FILES)
    for f in files:
        need(isinstance(f, dict) and isinstance(f.get("for"), str))
        if f["for"] not in NAMES:
            continue  # a system this version doesn't know
        need(f["for"] not in seen)
        need(f.get("name") == NAMES[f["for"]].format(version))
        need(whole(f.get("size"), 1, MAX_DOWNLOAD))
        need(isinstance(f.get("sha256"), str) and HASH.fullmatch(f["sha256"]))
        inside = f.get("contents")
        if inside is not None or f["for"] == "windows-x64":
            need(isinstance(inside, list) and len(inside) <= MAX_CONTENTS)
            for c in inside:
                need(isinstance(c, dict) and isinstance(c.get("name"), str) and MEMBER.fullmatch(c["name"]) and not c["name"].endswith("."))
                need(whole(c.get("size"), 1, MAX_DOWNLOAD))
                need(isinstance(c.get("sha256"), str) and HASH.fullmatch(c["sha256"]))
        if f["for"] == "windows-x64":
            names = [c["name"].lower() for c in inside]
            need(len(set(names)) == len(names) and any(c["name"] == "Glide.exe" for c in inside))
        seen[f["for"]] = f
    notes = o.get("notes", [])
    need(isinstance(notes, list) and len(notes) <= MAX_NOTES)
    clean = []
    for n in notes:
        need(isinstance(n, dict) and isinstance(n.get("kind"), str) and isinstance(n.get("text"), str))
        text = "".join(c for c in n["text"] if ord(c) >= 32 and not 127 <= ord(c) < 160 and c not in "\u2028\u2029\u202a\u202b\u202c\u202d\u202e\u2066\u2067\u2068\u2069")
        clean.append({"kind": n["kind"] if n["kind"] in ("new", "fixed") else "changed", "text": text[:MAX_NOTE]})
    return {"version": version, "date": date, "number": o["number"], "files": seen, "notes": clean}


def open_list(data, verify):
    """`verify(signature, message)`: the name of the project's key that made it, or None. The list has
    it as "key"."""
    line, sep, payload = data.partition(b"\n")
    m = re.fullmatch(re.escape(MAGIC).encode() + rb" ([A-Za-z0-9+/]{86}==)", line)
    if len(data) > MAX_LIST or not sep or not m:
        raise Refused("format")
    signature = base64.b64decode(m.group(1))
    if base64.b64encode(signature) != m.group(1):
        raise Refused("format")
    key = verify(signature, message(payload))
    if not key:
        raise Refused("signature")
    return {**parse(payload), "key": key}


def decide(found, running, seen_number, seen_version, now):
    """"newer" or "current". Raises Refused("old") or ("future"). `seen_…`: the highest that this computer
    has seen signed with the same key."""
    v = version_key(found["version"])
    if found["number"] > now + MAX_AHEAD:
        raise Refused("future")
    if found["number"] < seen_number or (seen_version and v < version_key(seen_version)):
        raise Refused("old")
    if v > version_key(running):
        return "newer"
    if now - found["number"] > MAX_AGE:
        raise Refused("old")
    return "current"


class Memory:
    """What a computer remembers of the lists it was shown. `order`: the names of its keys, as in the
    keys file. The spare is after the key in use, and a list from it withdraws every key before it for
    good: what those have signed, or will, no longer counts."""
    def __init__(self, order):
        self.order, self.seen, self.withdrawn = order, {}, []

    def look(self, data, verify, running, now):
        found = open_list(data, lambda *a: (lambda k: None if k in self.withdrawn else k)(verify(*a)))
        return self._remember(found, running, now)

    def look_paired(self, data, pairs, verify, running, now):
        found = open_paired(data, pairs, verify, self.withdrawn)
        self.order = [b64(ed) for _, ed, _ in pairs]
        return self._remember(found, running, now)

    def _remember(self, found, running, now):
        """Only after opening the list with the keys still in use."""
        key = found["key"]
        if found["number"] > now + MAX_AHEAD:
            raise Refused("future")
        for k in self.order[:self.order.index(key)]:
            if k not in self.withdrawn:
                self.withdrawn.append(k)
            self.seen.pop(k, None)
        number, version = self.seen.get(key, (0, ""))
        result = decide(found, running, number, version, now)
        if not version or version_key(version) < version_key(found["version"]):
            version = found["version"]
        self.seen[key] = (max(number, found["number"]), version)
        return result


LINKS = ("Glide.app/Contents/MacOS/glide-host", "Glide.app/Contents/MacOS/glide-viewer")
MAX_APP = 1 << 29  # all of it, unpacked
PART = re.compile(r"[A-Za-z0-9_+-][A-Za-z0-9._+ -]*")


def mac_zip(b):
    """What is wrong with the Mac's download, or None. macOS's own program unpacks it, before the app's
    signature can be checked, so nothing in it may lead out of the folder: only files and folders of
    Glide.app, each in a folder that is there already, and the two links to Glide itself. Both lists of
    names that a zip has must be the same, with nothing in between: neither between two entries nor inside
    one, where a program that reads from the start would find it. So every entry is unpacked, in memory."""
    if len(b) < 22 or b[-22:-18] != b"PK\5\6":
        return "no end, or something after it"
    disk, first, here, count, size, start, comment = struct.unpack("<4H2IH", b[-18:])
    if disk or first or comment or here != count or not 1 <= count <= 1000 or start + size != len(b) - 22:
        return "its table isn't at the end"

    def extra(x):
        while x:
            if len(x) < 4 or x[:2] not in (b"UX", b"UT", b"ux") or len(x) < 4 + int.from_bytes(x[2:4], "little"):
                return False
            x = x[4 + int.from_bytes(x[2:4], "little"):]
        return True

    def is_whole(data, method, crc, whole):
        """What is packed ends exactly where its entry ends, and is what the table says."""
        if method == 0:
            return len(data) == whole and zlib.crc32(data) == crc
        z, sum_, size = zlib.decompressobj(-15), 0, 0
        while not z.eof:
            try:
                part = z.decompress(data, 1 << 16)
            except zlib.error:
                return False
            sum_, size, data = zlib.crc32(part, sum_), size + len(part), z.unconsumed_tail
            if size > whole or not (part or data or z.eof):
                return False
        return not z.unused_data and not data and (sum_, size) == (crc, whole)
    at, end, kinds, total = start, 0, {}, 0
    for _ in range(count):
        if at + 46 > len(b) - 22:
            return "its table is cut off"
        sig, made, _, flags, method, _, _, crc, packed, whole, n, x, c, disk, _, attributes, offset = struct.unpack("<4s6H3I5H2I", b[at:at + 46])
        name, more = b[at + 46:at + 46 + n], b[at + 46 + n:at + 46 + n + x]
        at += 46 + n + x
        if sig != b"PK\1\2" or at > len(b) - 22 or made >> 8 != 3 or flags & ~8 or method not in (0, 8) or c or disk or not extra(more):
            return "an entry of a kind that isn't used"
        try:
            text = name.decode("ascii")
        except ValueError:
            return "a strange name"
        mode = attributes >> 16
        kind = {0o040000: "folder", 0o100000: "file", 0o120000: "link"}.get(mode & 0o170000)
        path = text[:-1] if kind == "folder" and text.endswith("/") else text
        parts = path.split("/")
        if not all(PART.fullmatch(p) for p in parts) or parts[0] != "Glide.app" or (kind == "folder") != text.endswith("/"):
            return "a name outside Glide.app"
        if kind is None or mode & 0o7000 or (kind == "folder" and whole) or path.lower() in kinds:
            return "a strange entry, or one that is there twice"
        if len(parts) > 1 and kinds.get("/".join(parts[:-1]).lower()) != "folder":
            return "an entry without its folder"
        if offset != end or offset + 30 > start:
            return "something between two entries"
        lsig, _, lflags, lmethod, _, _, lcrc, lpacked, lwhole, ln, lx = struct.unpack("<4s5H3I2H", b[offset:offset + 30])
        data = offset + 30 + ln + lx
        end = data + packed + (16 if flags & 8 else 0)
        known = (0, 0, 0) if flags & 8 else (crc, packed, whole)
        if end > start or lsig != b"PK\3\4" or (lflags, lmethod) != (flags, method) or b[offset + 30:offset + 30 + ln] != name or not extra(b[offset + 30 + ln:data]):
            return "an entry that its table describes in another way"
        if (lcrc, lpacked, lwhole) not in (known, (crc, packed, whole)) or (flags & 8 and b[data + packed:end] != struct.pack("<4s3I", b"PK\7\x08", crc, packed, whole)):
            return "an entry that its table describes in another way"
        total += whole
        if total > MAX_APP or (method == 0 and (packed != whole or flags & 8)):
            return "a size that can't be, or can't be told"
        if not is_whole(b[data:data + packed], method, crc, whole):
            return "an entry that isn't what its table says"
        if kind == "link" and (path not in LINKS or method or b[data:data + packed] != b"Glide"):
            return "a link that isn't Glide's"
        kinds[path.lower()] = kind
    return None if end == start and at == len(b) - 22 else "something between the entries and the table"


# --- keys ----------------------------------------------------------------------------------------

KEY_FILE = re.compile(rb"(?:[\x20-\x7e]|\r?\n)*")
P = 2 ** 255 - 19
# The points of small order, by their y: anybody can sign for such a key.
WEAK = {0, 1, P - 1, P, P + 1, *(int.from_bytes(bytes.fromhex(h), "little") for h in (
    "26e8958fc2b227b045c3f489f2ef98f0d5dfac05d3c63339b13802886d53fc05", "c7176a703d4dd84fba3c0b760d10670f2a2053fa2c39ccc64ec7fd7792ac037a"))}


def is_key(raw):
    """32 bytes that are a point of the curve, and none of the weak ones."""
    y = int.from_bytes(raw, "little") & (2 ** 255 - 1)
    d = -121665 * pow(121666, -1, P)
    return len(raw) == 32 and y not in WEAK and pow((y * y - 1) * pow(d * y * y + 1, -1, P), (P - 1) // 2, P) == 1


def read_keys(data):
    """[(name, 32 bytes)]: one "name base64" per line, # for comments. The file is plain ASCII with the
    line ends of Unix or Windows: what looks like one line is one line for everybody who reads it. The
    apps read it the same way (`key_files` in docs/update-vectors.json)."""
    if not KEY_FILE.fullmatch(data):
        raise SystemExit("error: the key file has a character that doesn't belong there")
    out = []
    for line in data.decode("ascii").split("\n"):
        parts = line.split("#")[0].split()
        if parts:
            try:
                name, key = parts
                raw = base64.b64decode(key, validate=True)
            except ValueError:
                raise SystemExit(f"error: “{line.strip()}” is not a name and a key")
            if base64.b64encode(raw).decode() != key or not is_key(raw) or name in [n for n, _ in out] or raw in [k for _, k in out]:
                raise SystemExit(f"error: key “{name}” is wrong or there twice")
            out.append((name, raw))
    return out


def key_lines(keys):
    return "".join(f"  {n} {base64.b64encode(k).decode()}\n" for n, k in keys)


def same_keys(found, own, where):
    """The same names and keys in the same order: the first one signs, and a list from a later one can't be undone."""
    if len(own) < 2:
        raise SystemExit("error: your own list of keys must have both")
    if found != own:
        raise SystemExit(f"error: the keys in {where} are not yours. Sign and publish nothing.\nThere:\n{key_lines(found)}Yours:\n{key_lines(own)}")


SPKI = bytes.fromhex("302a300506032b6570032100")  # SubjectPublicKeyInfo of an Ed25519 key, up to the key
PKCS8 = bytes.fromhex("302e020100300506032b657004220420")  # PrivateKeyInfo of one, up to the key


def openssl():
    """The program: OpenSSL 3 or newer. The one that comes with macOS is another and can't do this."""
    for p in (os.environ.get("OPENSSL"), "openssl", "/opt/homebrew/opt/openssl@3/bin/openssl", "/usr/local/opt/openssl@3/bin/openssl"):
        try:
            if p and re.match(r"OpenSSL ([3-9]|\d\d)\.", subprocess.run([p, "version"], capture_output=True, text=True).stdout):
                return p
        except OSError:
            pass
    raise SystemExit("error: needs OpenSSL 3 (on a Mac: brew install openssl@3)")


def openssl_sign(key, msg):
    """`key`: the file of the private key, whose password openssl asks for itself, or the 32 bytes of the
    key, which openssl gets through a pipe: then nothing writes them to a disk."""
    way = {"args": ["-inkey", key]} if isinstance(key, str) else {"args": ["-keyform", "DER", "-inkey", "/dev/stdin"], "input": PKCS8 + key}
    with tempfile.TemporaryDirectory() as d:
        m, out = os.path.join(d, "m"), os.path.join(d, "s")
        with open(m, "wb") as f:
            f.write(msg)
        if subprocess.run([openssl(), "pkeyutl", "-sign", "-rawin", *way["args"], "-in", m, "-out", out], input=way.get("input")).returncode:
            raise SystemExit("error: not signed")
        with open(out, "rb") as f:
            return f.read()


def openssl_verify(keys):
    def verify(signature, msg):
        with tempfile.TemporaryDirectory() as d:
            p = lambda n: os.path.join(d, n)
            for n, b in (("m", msg), ("s", signature)):
                with open(p(n), "wb") as f:
                    f.write(b)
            for name, raw in keys:
                with open(p("k"), "wb") as f:
                    f.write(SPKI + raw)
                r = subprocess.run([openssl(), "pkeyutl", "-verify", "-pubin", "-keyform", "DER", "-inkey", p("k"),
                                    "-rawin", "-in", p("m"), "-sigfile", p("s")], capture_output=True)
                if r.returncode == 0:
                    return name
        return None
    return verify


def check(directory, keys, version, path):
    """What is checked before the list is published: the apps would take it, for these files."""
    with open(path, "rb") as f:
        found = open_list(f.read(), openssl_verify(keys))
    if found["key"] != keys[0][0]:
        # Every Glide that sees a list of a later key never again takes one of the keys before it.
        raise SystemExit(f"error: signed with “{found['key']}”, but the first key of this release is “{keys[0][0]}”. Don't reorder "
                         "the two-field file. See docs/RELEASING.md, “If the key leaks or is lost”")
    if found["version"] != version or set(found["files"]) != set(RELEASED):
        raise SystemExit(f"error: the list is for {found['version']} and {sorted(found['files'])}")
    for f in found["files"].values():
        p = os.path.join(directory, f["name"])
        if os.path.getsize(p) != f["size"] or sha256_file(p) != f["sha256"]:
            raise SystemExit(f"error: {f['name']} is not the file in the list")
    return found


# --- second signature (reference only, no release uses it) ----------------------------------------

LIST_CONTEXT = b"glide-update-mldsa65-v1"
PAIR_CONTEXT = b"glide-update-pair-v1"
ML_KEY = 1952
ML_SIGNATURE = 3309
ML_BASE64 = rb"([A-Za-z0-9+/]{4412})"
ML_HEADER = re.compile(LIST_CONTEXT + b" " + ML_BASE64 + b"\n")
ML_LINE = 4437  # label, space, signature and LF
ML_SPKI = bytes.fromhex("308207b2300b0609608648016503040312038207a100")
ML_PKCS8 = bytes.fromhex("3034020100300b060960864801650304031204228020")  # seed only


def b64(data):
    return base64.b64encode(data).decode("ascii")


def read_pairs(data):
    """Two ordered (name, Ed25519, ML-DSA-65) triples, or none. Same text rules as read_keys."""
    if not KEY_FILE.fullmatch(data):
        return []
    pairs = []
    for line in data.decode("ascii").split("\n"):
        fields = line.partition("#")[0].split()
        if not fields:
            continue
        try:
            name, e, m = fields
            ed, ml = (base64.b64decode(s, validate=True) for s in (e, m))
        except ValueError:
            return []
        if b64(ed) != e or b64(ml) != m or not is_key(ed) or len(ml) != ML_KEY:
            return []
        if any(name == n or ed == a or ml == b for n, a, b in pairs):
            return []
        pairs.append((name, ed, ml))
    return pairs if len(pairs) == 2 else []


def check_proofs(data, pairs, verify):
    """One signature of each raw Ed25519 key, in order, with the separate proof context."""
    if len(pairs) != 2 or not KEY_FILE.fullmatch(data):
        return False
    lines = data.splitlines()
    if len(lines) != len(pairs):
        return False
    for line, (_, ed, ml) in zip(lines, pairs):
        key, _, sig = line.partition(b" ")
        if key != base64.b64encode(ed) or not re.fullmatch(ML_BASE64, sig):
            return False
        if not verify(ml, base64.b64decode(sig), ed, PAIR_CONTEXT):
            return False
    return True


def wrap_paired(inner, signature):
    if len(signature) != ML_SIGNATURE or len(inner) > MAX_LIST:
        raise Refused("format")
    return LIST_CONTEXT + b" " + base64.b64encode(signature) + b"\n" + inner


def open_paired(data, pairs, verify, withdrawn=()):
    """Open glide-update-2.txt with read_pairs' result. The signer ID is the Ed25519 key in base64."""
    if len(pairs) != 2 or len(data) > ML_LINE + MAX_LIST:
        raise Refused("format")
    data = bytes(data)
    header = ML_HEADER.fullmatch(data[:ML_LINE])
    if not header:
        raise Refused("format")
    signature, inner = base64.b64decode(header[1]), data[ML_LINE:]

    def both(sig, msg):
        for _, ed, ml in pairs:
            if b64(ed) not in withdrawn and verify(ed, sig, msg):
                return b64(ed) if verify(ml, signature, inner, LIST_CONTEXT) else None
        return None

    # open_list checks the exact inner header, calls both, then and only then reads JSON.
    return open_list(inner, both)


def ml_private(seed):
    if len(seed) != 32:
        raise ValueError("an ML-DSA-65 seed has 32 bytes")
    return ML_PKCS8 + seed


def ml_public(program, seed):
    der = subprocess.run([program, "pkey", "-inform", "DER", "-pubout", "-outform", "DER"],
                         input=ml_private(seed), capture_output=True, check=True).stdout
    if not der.startswith(ML_SPKI) or len(der) != len(ML_SPKI) + ML_KEY:
        raise ValueError("expected an ML-DSA-65 public key")
    return der[len(ML_SPKI):]


def _pkeyutl(program, key, msg, context, *args, signature=None):
    """Only the message and a public signature may go to disk. `key`: as DER, which goes through a pipe, or the name of
    a file, whose password openssl asks for itself."""
    with tempfile.TemporaryDirectory() as d:
        path = os.path.join(d, "message")
        with open(path, "wb") as f:
            f.write(msg)
        cmd = [program, "pkeyutl", "-rawin", "-in", path, *(["-inkey", key] if isinstance(key, str) else ["-keyform", "DER", "-inkey", "/dev/stdin"]), *args]
        if context:
            cmd.extend(["-pkeyopt", "context-string:" + context.decode("ascii")])
        if signature is not None:
            sig = os.path.join(d, "signature")
            with open(sig, "wb") as f:
                f.write(signature)
            cmd.extend(["-verify", "-pubin", "-sigfile", sig])
        else:
            cmd.append("-sign")
        return subprocess.run(cmd, input=None if isinstance(key, str) else key, capture_output=True, check=signature is None)


def ml_sign(program, seed, msg, context):
    """Pure ML-DSA-65 with fresh randomness."""
    if context not in (LIST_CONTEXT, PAIR_CONTEXT):
        raise ValueError("expected a list or pair context")
    sig = _pkeyutl(program, ml_private(seed), msg, context).stdout
    if len(sig) != ML_SIGNATURE:
        raise ValueError("expected an ML-DSA-65 signature")
    return sig


def paired_verify(program):
    """The same executable for both algorithms. No context argument means Ed25519."""
    def verify(key, sig, msg, context=None):
        der = (SPKI if context is None else ML_SPKI) + key
        return _pkeyutl(program, der, msg, context, signature=sig).returncode == 0
    return verify


def paired_openssl():
    """Find a working OpenSSL before asking for any key. Probe only with public test data."""
    import shutil
    seed, msg = bytes(range(32)), b"Glide update test"
    for candidate in (os.environ.get("OPENSSL"), "openssl", "/opt/homebrew/opt/openssl@3/bin/openssl", "/usr/local/opt/openssl@3/bin/openssl"):
        if not candidate or not (path := shutil.which(candidate)):
            continue
        program = os.path.abspath(path)
        try:
            pub = ml_public(program, seed)
            sig = ml_sign(program, seed, msg, LIST_CONTEXT)
            verify = paired_verify(program)
            if verify(pub, sig, msg, LIST_CONTEXT) and not verify(pub, sig, msg, PAIR_CONTEXT):
                return program
        except (OSError, ValueError, subprocess.CalledProcessError):
            pass
    raise SystemExit("error: needs OpenSSL 3.5 or newer with ML-DSA-65 (on a Mac: brew install openssl@3)")


# --- the keys in 1Password -------------------------------------------------------------------------

# The two items, of the kind "SSH key": 1Password makes that kind itself, so the private half is never in a file.
ITEMS = (("current", "Glide update key"), ("spare", "Glide spare key"))


def op(*args):
    try:
        r = subprocess.run(["op", *args], stdout=subprocess.PIPE)
    except OSError:
        raise SystemExit("error: needs 1Password's command-line tool (on a Mac: brew install 1password-cli)")
    if r.returncode:
        raise SystemExit("error: 1Password didn't answer. In its app: Settings → Developer → Integrate with 1Password CLI")
    return r.stdout


def ssh_strings(b):
    """The parts of an OpenSSH blob, each with its length before it."""
    while b:
        n = int.from_bytes(b[:4], "big")
        if len(b) < 4 + n:
            raise ValueError("cut off")
        yield b[4:4 + n]
        b = b[4 + n:]


def ssh_public(text):
    """The 32 bytes in "ssh-ed25519 AAAA… name"."""
    try:
        kind, blob = text.split()[:2]
        name, raw = ssh_strings(base64.b64decode(blob, validate=True))
        if kind != "ssh-ed25519" or name != b"ssh-ed25519" or not is_key(raw):
            raise ValueError("another kind")
        return raw
    except ValueError:
        raise SystemExit("error: that is not the public half of an Ed25519 key")


def ssh_private(text, public):
    """The 32 bytes of the private key in OpenSSH's format without a password. `public`: its other half."""
    try:
        lines = text.split()
        blob = base64.b64decode("".join(lines[4:-4]), validate=True)
        magic = b"openssh-key-v1\0"
        head = magic + b"".join(len(x).to_bytes(4, "big") + x for x in (b"none", b"none", b"")) + (1).to_bytes(4, "big")
        if lines[:4] != "-----BEGIN OPENSSH PRIVATE KEY-----".split() or not blob.startswith(head):
            raise ValueError("another format")
        _, inner = ssh_strings(blob[len(head):])
        parts = ssh_strings(inner[8:])  # after two check numbers
        kind, pub, both = next(parts), next(parts), next(parts)
        if inner[:4] != inner[4:8] or kind != b"ssh-ed25519" or len(both) != 64 or pub != public or both[32:] != public:
            raise ValueError("another key")
        return both[:32]
    except (ValueError, StopIteration):
        # Without the reason: it could show a part of the key.
        raise SystemExit("error: 1Password gave no Ed25519 key that belongs to its public half") from None


def ssh_public_halves(ask):
    """The public halves in the order of the app's file, and where each item is: (vault, item)."""
    items = json.loads(ask("item", "list", "--categories", "SSH Key", "--format", "json") or b"[]")
    keys, where = [], []
    for name, title in ITEMS:
        found = [i for i in items if i["title"] == title]
        if len(found) != 1:
            raise SystemExit(f"error: 1Password has {len(found)} SSH keys with the name “{title}”, not one")
        where.append((found[0]["vault"]["id"], found[0]["id"]))
        keys.append((name, ssh_public(ask("read", "op://%s/%s/public key" % where[-1]).decode())))
    return keys, where


def ssh_keys(ask=op):
    """The public halves in the order of the app's file, and the way to the first one's private half."""
    keys, where = ssh_public_halves(ask)
    return keys, lambda: ssh_private(ask("read", "op://%s/%s/private key?ssh-format=openssh" % where[0]).decode(), keys[0][1])


def op_quiet(*args, input=None):
    """`op` for the ML-DSA-65 keys. Nothing that it prints is ever shown, errors neither: they can repeat what it
    was given. Settings of the shell that would lead to another account or to an old answer don't count."""
    keep = ("OP_BIOMETRIC_UNLOCK_ENABLED", "OP_CONFIG_DIR", "OP_SESSION")
    env = {k: v for k, v in os.environ.items() if not k.startswith("OP_") or k.startswith(keep)}
    try:
        r = subprocess.run(["op", *args, "--cache=false"], env=env, capture_output=True, **({"stdin": subprocess.DEVNULL} if input is None else {"input": input}))
    except OSError:
        raise SystemExit("error: needs 1Password's command-line tool (on a Mac: brew install 1password-cli)") from None
    if r.returncode:
        raise SystemExit("error: 1Password didn't do it, or you said no. What it says isn't shown here, because it could contain a part of a key. "
                         "In its app: Settings → Developer → Integrate with 1Password CLI")
    return r.stdout


def no_core_dumps():
    """If a program crashes, the system can write its memory into a file, with a key in it. Not for this one, and not for
    those that it starts: they inherit both limits, and can't raise them again."""
    try:
        import resource
        resource.setrlimit(resource.RLIMIT_CORE, (0, 0))
    except (ImportError, OSError, ValueError):
        raise SystemExit("error: can't switch off core dumps on this system, and one could leave a private key on the disk. Nothing was made or signed. Use a Mac or Linux") from None


class OnePassword:
    """Where the ML-DSA-65 keys are. `new_keys` knows no more about the place than `signers`, `find`, `create`,
    `seed` and `lost`, so that another one can take its place.

    Each key is an item of its own next to the two SSH keys, which stay as they are. It is found by its tag and by the
    Ed25519 key it belongs to, never by its name. So when the spare moves up, only the SSH keys get other names.
    Nothing here changes or deletes an item, or asks for a whole one: that would bring the seed along. Every call names
    the account, and every one about an item its vault. Only the search looks everywhere, for an item that was moved."""
    TAG = "glide-update-mldsa65"
    TITLE = "Glide ML-DSA-65 key for "

    def __init__(self, account=None, ask=op_quiet, wait=time.sleep):
        self.wait = wait
        accounts = self._json(ask("account", "list", "--format", "json"))
        mine = [a for a in accounts if account in (None, a["url"], a["account_uuid"], a["user_uuid"])]
        if len(mine) != 1:
            choices = sorted(f"{a['account_uuid']} ({a['email']})" for a in accounts)
            help_text = "Choose with --account: " + ", ".join(choices) if choices else "In its app: Settings → Developer → Integrate with 1Password CLI"
            raise SystemExit(f"error: {len(mine)} accounts of 1Password fit, not one. {help_text}")
        self.account, self.address = mine[0]["account_uuid"], mine[0]["url"]
        self.ask = lambda *args, **more: ask(*args, "--account", self.account, **more)
        self.keys, where = ssh_public_halves(self.ask)
        if len({v for v, _ in where}) != 1:
            raise SystemExit("error: the two SSH keys are in different vaults of 1Password")
        self.vault, self.first = where[0]

    def destination(self):
        account = self._json(self.ask("account", "get", "--format", "json"))
        vault = self._json(self.ask("vault", "get", self.vault, "--format", "json"))
        if not isinstance(account, dict) or not isinstance(vault, dict) or vault.get("id") != self.vault or not vault.get("name"):
            raise SystemExit("error: can't identify the account and vault in 1Password")
        return f"1Password account {account.get('name') or self.address!r} ({self.account}), vault {vault['name']!r} ({self.vault})"

    @staticmethod
    def _json(answer):
        try:
            return json.loads(answer or b"[]")
        except ValueError:
            raise SystemExit("error: 1Password gave an answer of another kind") from None

    def _list(self, *more):
        return self._json(self.ask("item", "list", *more, "--format", "json"))

    def _field(self, item, label, kind="STRING", size=32):
        """The bytes in one field. There must be exactly one with this name, written as `create` does it."""
        try:
            got = self._json(self.ask("item", "get", item["id"], "--vault", item["vault"]["id"], "--fields", f"label={label}", "--format", "json",
                                      *(["--reveal"] if kind == "CONCEALED" else [])))
        except SystemExit:
            raise SystemExit(f"error: 1Password didn't give the field “{label}” of the item “{item['title']}”: it isn't there, or you said no") from None
        got = got if isinstance(got, list) else [got]
        try:
            if len(got) != 1 or (got[0]["label"], got[0]["type"]) != (label, kind):
                raise ValueError
            raw = base64.b64decode(got[0]["value"], validate=True)
            if len(raw) != size or b64(raw) != got[0]["value"]:
                raise ValueError
            return raw
        except (ValueError, KeyError, TypeError):
            raise SystemExit(f"error: the item “{item['title']}” in 1Password doesn't have exactly one field “{label}” as this tool writes it") from None

    def title(self, ed):
        return self.TITLE + b64(ed)[:8]

    def lost(self, ed):
        return f"“{self.title(ed)}” with the tag {self.TAG} and {b64(ed)} in its field ed25519, in the vault {self.vault}"

    def signers(self):
        """[(name, Ed25519 key)] of the first key and the spare."""
        return self.keys

    def find(self, ed):
        """(item, ML-DSA-65 key) of the partner of `ed`, or None if there is none. Reads only what is public."""
        tagged = [i for i in self._list("--tags", self.TAG, "--include-archive") if self.TAG in i.get("tags", [])]
        found = [i for i in tagged if self._field(i, "ed25519") == ed]
        if not found:
            if any(i["title"] == self.title(ed) for i in self._list("--categories", "Secure Note", "--include-archive")):
                raise SystemExit(f"error: “{self.title(ed)}” in 1Password has lost its tag or belongs to another key. Look at it: it must be {self.lost(ed)}")
            return None
        if len(found) != 1:
            raise SystemExit(f"error: 1Password has {len(found)} items for one key, not one. It must be {self.lost(ed)}. Delete none before you know which one is in a release")
        if found[0]["vault"]["id"] != self.vault:
            raise SystemExit(f"error: “{found[0]['title']}” is in another vault of 1Password. Move it back: it must be {self.lost(ed)}")
        if found[0]["id"] not in [i["id"] for i in self._list("--tags", self.TAG)]:
            raise SystemExit(f"error: “{found[0]['title']}” is in the archive of 1Password. Take it out again: it must be {self.lost(ed)}")
        return found[0], self._field(found[0], "mldsa65", size=ML_KEY)

    def retry(self, ed):
        return f"Wait a few minutes and run the same command on this Mac again. Look for {self.lost(ed)}."

    def create(self, ed, public, seed, remember=None):
        """A new item, found again as `find` will find it from now on. The seed goes through a pipe."""
        field = lambda label, raw, kind="STRING": {"id": label, "label": label, "type": kind, "value": b64(raw)}
        item = {"title": self.title(ed), "category": "SECURE_NOTE", "tags": [self.TAG],
                "fields": [field("ed25519", ed), field("mldsa65", public), field("seed", seed, "CONCEALED")]}
        again = self.retry(ed)
        try:
            made = json.loads(self.ask("item", "create", "-", "--vault", self.vault, "--format", "json", input=json.dumps(item).encode()))["id"]
        except (SystemExit, KeyboardInterrupt, ValueError, KeyError, TypeError):
            raise SystemExit(f"error: it isn't clear whether 1Password made the item. {again}") from None
        if not isinstance(made, str) or not made:
            raise SystemExit(f"error: no item ID from 1Password. {again}")
        if remember:
            remember(made)
        for _ in range(5):
            found = self.find(ed)
            if found:
                break
            self.wait(2)
        else:
            raise SystemExit(f"error: 1Password made the item and doesn't show it yet. {again}")
        if found[0]["id"] != made or found[1] != public:
            raise SystemExit(f"error: 1Password gives back something else than it was given. Look at the item: {self.lost(ed)}")
        return found

    def seed(self, found):
        return self._field(found[0], "seed", "CONCEALED")

    def pairs(self):
        """[(name, Ed25519 key, ML-DSA-65 key)], as in the app's file. Reads only what is public, and makes nothing."""
        self.found = [self.find(ed) for _, ed in self.keys]
        for (name, ed), item in zip(self.keys, self.found):
            if not item:
                raise SystemExit(f"error: 1Password has no ML-DSA-65 key for “{name}”, so nothing is signed. Looked for: {self.lost(ed)}")
        return [(name, ed, item[1]) for (name, ed), item in zip(self.keys, self.found)]

    def private(self):
        """Both private halves of the first pair, as DER. Nobody asks for those of the spare."""
        text = self.ask("read", f"op://{self.vault}/{self.first}/private key?ssh-format=openssh").decode("ascii", "replace")
        return PKCS8 + ssh_private(text, self.keys[0][1]), ml_private(self.seed(self.found[0]))


class KeyFiles:
    """The first pair in two files next to public.txt: x.pem, and x-mldsa65.pem for its ML-DSA-65 key."""
    def __init__(self, path):
        self.files = path, "-mldsa65".join(os.path.splitext(path))

    def pairs(self):
        for path in self.files:
            if not os.path.isfile(path):
                raise SystemExit(f"error: there is no {path}. This release needs both signatures, so both files")
        found = read_pairs(own_file(self.files[0]))
        if not found:
            raise SystemExit("error: your public.txt doesn't have two complete pairs")
        return found

    def private(self):
        return self.files


class PipedKeys:
    """On GitHub: the private keys as PEM on standard input, first Ed25519, then ML-DSA-65. No list of its own to compare with."""
    def __init__(self, data):
        self.pems = re.findall(rb"-----BEGIN PRIVATE KEY-----[^-]+-----END PRIVATE KEY-----", data)
        if not self.pems:
            raise SystemExit("error: no private key on standard input")

    def pairs(self):
        if len(self.pems) != 2:
            raise SystemExit("error: this release needs both signatures, and there aren't two private keys on standard input")

    def private(self):
        # Without the reason: it could show a part of the key.
        try:
            return tuple(subprocess.run([openssl(), "pkey", "-outform", "DER"], input=pem + b"\n", capture_output=True, check=True).stdout for pem in self.pems)
        except subprocess.CalledProcessError:
            raise SystemExit("error: openssl can't read the private key on standard input") from None

    def ed25519(self):
        der = self.private()[0]
        if not der.startswith(PKCS8) or len(der) != len(PKCS8) + 32:
            raise SystemExit("error: the first private key on standard input isn't an Ed25519 key")
        return der[len(PKCS8):]


def own_file(key):
    """public.txt next to a key: the public halves as they were made."""
    try:
        with open(os.path.join(os.path.dirname(os.path.abspath(key)), "public.txt"), "rb") as f:
            return f.read()
    except OSError as e:
        raise SystemExit(f"error: can't read your own list of keys: {e}")


# --- a release on GitHub ---------------------------------------------------------------------------

REPO = "sudoBrandino/glide"
KEYS = "packaging/update-keys.txt"


def gh(*args):
    r = subprocess.run(["gh", *args], stdout=subprocess.PIPE)
    if r.returncode:
        raise SystemExit(f"error: gh {' '.join(args[:3])} failed")
    return r.stdout


def attested(path, tag, sha, ask):
    """Built by this repository's release workflow, from this tag and this commit, on GitHub's machines."""
    ask("attestation", "verify", path, "--repo", REPO, "--source-ref", f"refs/tags/{tag}",
        "--source-digest", sha, "--signer-workflow", f"{REPO}/.github/workflows/release.yml", "--deny-self-hosted-runners")
    return path


def download(tag, sha, system, directory, ask):
    """One file of a release, with its attestation checked."""
    name = NAMES[system].format(tag[1:])
    ask("release", "download", tag, "--repo", REPO, "--dir", directory, "--pattern", name)
    return attested(os.path.join(directory, name), tag, sha, ask)


class Tag:
    """The commit of a release. The tag is looked up once: everything after that is asked of its commit.
    `commit`: the one that is expected."""
    def __init__(self, tag, ask=gh, commit=None):
        self.tag, self.version, self.ask = tag, tag[1:], ask
        if tag[:1] != "v" or not VERSION.fullmatch(self.version):
            raise SystemExit(f"error: {tag} is not the tag of a release (vX.Y.Z)")
        self.sha = self.api(f"commits/refs/tags/{tag}", "--jq", ".sha").decode().strip()
        if not re.fullmatch(r"[0-9a-f]{40}", self.sha) or (commit and commit != self.sha):
            raise SystemExit(f"error: {tag} is {self.sha}, not {commit}")
        if self.api(f"compare/main...{self.sha}", "--jq", ".status").decode().strip() not in ("identical", "behind"):
            raise SystemExit(f"error: {self.sha} is not on main")
        if self.text("VERSION").strip() != self.version:
            raise SystemExit(f"error: VERSION at {tag} is {self.text('VERSION').strip()}")
        self.keys = self.content(KEYS)
        self.set = key_set(self.keys, f"at {tag}")
        # One signature, as for 1.0.0 and 1.1.1: only with exactly their two keys. Nothing that is missing leads here.
        self.single = self.set[0][1] is None

    def api(self, path, *more):
        return self.ask("api", f"repos/{REPO}/{path}", *more)

    def content(self, path):
        return self.api(f"contents/{path}?ref={self.sha}", "-H", "Accept: application/vnd.github.raw+json")

    def text(self, path):
        return self.content(path).decode()

    def headline(self):
        return self.api(f"commits/{self.sha}", "--jq", '.commit.committer.date + "  " + (.commit.message | split("\\n")[0])').decode().strip()


def fetch(tag, directory, commit=None, number=None, date=None, ask=gh, own=None):
    """Everything that must be true of a release before its list is signed, and then the list. Asks GitHub
    for all of it, so it doesn't matter where this runs. `own`: the keys that must be in it. `tag`: its name or a `Tag`."""
    t = tag if isinstance(tag, Tag) else Tag(tag, ask, commit)
    if not t.single:
        r = Release(t, directory, paired_openssl())
        same_pairs(r.pairs, own, t.tag)
        for i, (data, _) in r.carried.items():
            with open(os.path.join(directory, list_name(i)), "wb") as f:
                f.write(data)
        return r.payload(number, date), r.pairs, t.sha
    tag, version = t.tag, t.version
    keys = read_keys(t.keys)
    if own is not None:
        same_keys(keys, own, tag)
    draft = json.loads(ask("release", "view", tag, "--repo", REPO, "--json", "isDraft"))["isDraft"]
    newest = json.loads(ask("release", "view", "--repo", REPO, "--json", "tagName"))["tagName"]
    if draft and not version_key(newest[1:]) < version_key(version):
        raise SystemExit(f"error: {newest} is out already, so {tag} is not a new version")
    if not draft and newest != tag:
        raise SystemExit(f"error: {newest} is newer than {tag}: only the newest release gets a new list")
    for system in RELEASED:
        download(tag, t.sha, system, directory, ask)
    payload = make(directory, t.text("CHANGELOG.md"), version, number or int(time.time()), date or today())
    return payload, keys, t.sha


def today():
    return datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%d")


def release(tag, key, upload=True, ask=gh, confirm=input, vault=op, commit=None, folder=None, store=None):
    """All checks, the signatures and the upload, on a computer that has the key. Next to a key file is
    public.txt, with the public halves as they were made: the release must have exactly these.
    `key` None: they are in 1Password, which gives the private halves only after everything is checked and confirmed.
    `store`: makes the place of the keys for a release that needs two signatures, if `key` doesn't say it."""
    t = Tag(tag, ask, commit)
    if not t.single:
        return release_paired(t, store() if store else key if isinstance(key, PipedKeys) else KeyFiles(key) if key else OnePassword(), upload, confirm, folder or FOLDER)
    if key is None:
        own, private = ssh_keys(vault)
    elif isinstance(key, PipedKeys):
        own, private = None, key.ed25519
    else:
        own, private = read_keys(own_file(key)), lambda: key
    with tempfile.TemporaryDirectory() as d:
        payload, keys, sha = fetch(t, d, ask=ask, own=own)
        if own:
            print(f"The keys in {tag} are yours.")
        print(f"\n{payload.decode()}\n{tag} is commit {sha}, on main:")
        print("  " + t.headline())
        if confirm(f"Every Glide will offer this version. Sign it? Type {tag[1:]}: ").strip() != tag[1:]:
            raise SystemExit("not signed")
        path = os.path.join(d, FILE_NAME)
        with open(path, "wb") as f:
            f.write(wrap(payload, openssl_sign(private(), message(payload))))
        try:
            found = check(d, keys, tag[1:], path)
        except Refused as e:
            raise SystemExit(f"error: the apps in {tag} would refuse this list ({e}): is it the right key?")
        if upload:
            ask("release", "upload", tag, path, "--repo", REPO, "--clobber")
        else:
            with open(path, "rb") as f, open(FILE_NAME, "wb") as out:
                out.write(f.read())
        print(f"{FILE_NAME}: signed with the key “{found['key']}”" + (f", in {tag}. Next: python3 -I glide_update.py publish {tag}" if upload else ", in this folder."))


# --- key sets over time, and new ML-DSA-65 keys -------------------------------------------------------

RECORD = "packaging/update-key-sets.txt"
# The key file of 1.0.0 and 1.1.1. No other file without ML-DSA-65 keys counts as a key set.
LEGACY = (("current", "nDAEkTM1UV9eQbK1iJVSehRDOfGPRrZ7yPDRrOqQico="), ("spare", "TrSZH61hsPiDs9yN2pEcWR/ar36+caeO0Jm5kDwYSqo="))


def key_set(data, where):
    """[(Ed25519 key in base64, SHA-256 of the ML-DSA-65 key or None)] of a key file, the first signer first."""
    pairs = read_pairs(data)
    if pairs:
        return [(b64(e), hashlib.sha256(m).hexdigest()) for _, e, m in pairs]
    try:
        if tuple((n, b64(k)) for n, k in read_keys(data)) == LEGACY:
            return [(k, None) for _, k in LEGACY]
    except SystemExit:
        pass
    raise SystemExit(f"error: the key file {where} has neither two complete pairs nor exactly the keys of 1.1.1")


def continuity(published, new):
    """May a release have the key set `new` after `published`, every set that was ever in a release, oldest first?
    "same", "spare" (another spare), "promoted" (the spare moves up), "by hand" (two new pairs: no installed copy
    takes it) or "refused: …". A published Ed25519 key never gets another partner: this would look right
    everywhere but on the computers that are already installed."""
    eds, partners = [e for e, _ in new], [p for _, p in new]
    if len(new) != 2 or None in partners or len(set(eds)) != 2 or len(set(partners)) != 2:
        return "refused: it needs two different pairs"
    known = {pair for s in published for pair in s}
    for e, p in new:
        if any(q and (k == e) != (q == p) for k, q in known):
            return "refused: a published key would get another partner"
    last, ever = [e for e, _ in published[-1]], {e for e, _ in known}
    if eds == last:
        return "same"
    if eds[0] in last and eds[1] not in ever:
        return ("spare", "promoted")[last.index(eds[0])]
    return "refused: another order, or a key that was dropped, can't come back" if ever & set(eds) else "by hand"


def list_name(number):
    """The name of the list that the copies with this key set ask for. The first set is number 1."""
    return FILE_NAME if number == 1 else f"glide-update-{number}.txt"


def record_line(number, version, keys):
    return " ".join([list_name(number), version, *(f"{e} {p or '-'}" for e, p in keys)]) + "\n"


def read_record(data):
    """[(first version, key set)]: every set that was ever in a release. Same text rules as the key file. A line is the
    name of the list that this set reads, the first version, and for both signers the Ed25519 key and the SHA-256 of
    the ML-DSA-65 key, or - for the one set that has none."""
    out = []
    lines = [line.partition("#")[0].split() for line in data.decode("ascii").split("\n")] if KEY_FILE.fullmatch(data) else []
    for f in filter(None, lines):
        try:
            _, version, e1, p1, e2, p2 = f
            keys = [(e, None if p == "-" else p) for e, p in ((e1, p1), (e2, p2))]
            good = record_line(len(out) + 1, version, keys).split() == f and version_key(version) and (not out or version_key(out[-1][0]) < version_key(version))
            good = good and all(b64(base64.b64decode(e, validate=True)) == e and is_key(base64.b64decode(e)) and (p is None or HASH.fullmatch(p)) for e, p in keys)
        except ValueError:
            good = False
        # The first line is that of 1.0.0. After it a line is only there because something changed, in an allowed way.
        if good and out:
            change = continuity([k for _, k in out], keys)
            good = not change.startswith("refused") and (change != "same" or out[-1][1] != keys)
        elif good:
            good = version == "1.0.0" and keys == [(k, None) for _, k in LEGACY]
        if not good:
            raise SystemExit(f"error: line {len(out) + 1} of {RECORD} is wrong")
        out.append((version, keys))
    if not out:
        raise SystemExit(f"error: {RECORD} can't be read")
    return out


def packaged_keys(tag, sha, ask):
    """The key file in the finished Mac download of a release."""
    with tempfile.TemporaryDirectory() as d:
        path = download(tag, sha, "macos-universal", d, ask)
        with open(path, "rb") as f:
            wrong = mac_zip(f.read())
        if wrong:
            raise SystemExit(f"error: the Mac download of {tag}: {wrong}")
        with zipfile.ZipFile(path) as z:
            try:
                return z.read("Glide.app/Contents/Resources/update-keys.txt")
            except KeyError:
                raise SystemExit(f"error: the Mac download of {tag} has no key file") from None


def last_release(ask=gh):
    """Version, keys from the finished Mac download and history from the published commit."""
    found = json.loads(ask("release", "view", "--repo", REPO, "--json", "tagName,isDraft,isPrerelease"))
    tag = found["tagName"]
    if found["isDraft"] or found["isPrerelease"] or tag[:1] != "v" or not VERSION.fullmatch(tag[1:]):
        raise SystemExit(f"error: {tag} is not a published release")
    api = lambda path, *more: ask("api", f"repos/{REPO}/{path}", *more)
    sha = api(f"commits/refs/tags/{tag}", "--jq", ".sha").decode().strip()
    if not re.fullmatch(r"[0-9a-f]{40}", sha) or api(f"compare/main...{sha}", "--jq", ".status").decode().strip() not in ("identical", "behind"):
        raise SystemExit(f"error: {tag} is not on main")
    inside = packaged_keys(tag, sha, ask)
    if inside != api(f"contents/{KEYS}?ref={sha}", "-H", "Accept: application/vnd.github.raw+json"):
        raise SystemExit(f"error: the key file in the Mac download of {tag} is not the one at its tag. Make and sign nothing")
    keys = key_set(inside, f"in {tag}")
    # 1.1.1 predates the record. Its one entry is pinned in read_record.
    past = None if version_key(tag[1:]) <= version_key(OLD_READER[0]) else api(f"contents/{RECORD}?ref={sha}", "-H", "Accept: application/vnd.github.raw+json")
    return tag[1:], keys, past


def history_after(data, version, published, past):
    """The published file is an exact prefix. At most one new set can be waiting for release."""
    record = read_record(data)
    known = record[:1] if past is None else read_record(past)
    if past is not None and (not data.startswith(past) or record[:len(known)] != known):
        raise SystemExit(f"error: {RECORD} has changed the record published in v{version}. Only append to it")
    if known[-1][1] != published or version_key(known[-1][0]) > version_key(version):
        raise SystemExit(f"error: the last line of {RECORD} is not the key set that is in v{version}")
    if len(record) > len(known) and (len(record) != len(known) + 1 or version_key(record[-1][0]) <= version_key(version)):
        raise SystemExit(f"error: append at most one line to {RECORD}, for the next release after v{version}")
    return record, known


def copies(history, i):
    """The copies with the key set number `i`, in words."""
    return f"Glide {history[i - 1][0]} and later" + (f", before {history[i][0]}" if i < len(history) else "") + f" ({list_name(i)})"


SOME, ALL = "some copies can't take the new list", "everybody installs the next version by hand"


def key_history(ask=gh):
    """(version, every key set up to the newest release with its first version, partners on main that no release has yet)."""
    version, published, past = last_release(ask)
    sha = ask("api", f"repos/{REPO}/commits/main", "--jq", ".sha").decode().strip()
    main = lambda path: ask("api", f"repos/{REPO}/contents/{path}?ref={sha}", "-H", "Accept: application/vnd.github.raw+json")
    record, so_far = history_after(main(RECORD), version, published, past)
    if len(record) > len(so_far):
        # The key change can land before the release bump. Once VERSION changes it must agree.
        next_version = main("VERSION").decode().strip()
        if next_version not in (version, record[-1][0]):
            raise SystemExit(f"error: the new line of {RECORD} on main must name {next_version}")
    waiting = {e: p for keys in (*(k for _, k in record[len(so_far):]), key_set(main(KEYS), "on main")) for e, p in keys if p}
    return version, so_far, waiting


def made_public(program, seed):
    try:
        return ml_public(program, seed)
    except (OSError, ValueError, subprocess.SubprocessError):
        raise SystemExit("error: OpenSSL made no public key from this seed") from None


RESOLVE = "For recovery see docs/RELEASING.md, “The second kind of key”."


def sync_folder(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


class Creation:
    """Keep the public half even if the reply is lost. The folder survives loss of the note inside it."""
    def __init__(self, store, ed):
        self.store, self.ed = store, ed
        self.pending = os.path.join(FOLDER, "creating-" + ed.hex())
        self.done = os.path.join(FOLDER, "key-" + ed.hex())

    def save(self, item):
        self.note["item"] = item
        path = os.path.join(self.pending, "item.json")
        with open(path + ".new", "w") as f:
            json.dump(self.note, f)
            f.flush()
            os.fsync(f.fileno())
        os.replace(path + ".new", path)
        sync_folder(self.pending)

    def make(self, public, seed):
        os.mkdir(self.pending)
        self.note = dict(ed25519=b64(self.ed), mldsa65=b64(public), account=self.store.account, vault=self.store.vault,
                         when=datetime.datetime.now(datetime.timezone.utc).isoformat())
        self.save(None)
        sync_folder(FOLDER)
        try:
            found = self.store.create(self.ed, public, seed, self.save)
        except SystemExit as e:
            raise SystemExit(f"{e}\nSee {self.pending}. {RESOLVE}") from None
        os.rename(self.pending, self.done)
        sync_folder(FOLDER)
        return found

    def find(self):
        pending = os.path.lexists(self.pending)
        folder = self.pending if pending else self.done
        if not os.path.lexists(folder):
            return self.store.find(self.ed)
        problem = f"Look for {self.store.lost(self.ed)}. See {folder}. Restore the matching item or note. {RESOLVE}"
        try:
            with open(os.path.join(folder, "item.json")) as f:
                self.note = n = json.load(f)
            if (n["ed25519"], n["account"], n["vault"]) != (b64(self.ed), self.store.account, self.store.vault):
                raise ValueError
            datetime.datetime.fromisoformat(n["when"])
            if not (pending and n["item"] is None) and not (isinstance(n["item"], str) and n["item"]):
                raise ValueError
            if len(base64.b64decode(n["mldsa65"], validate=True)) != ML_KEY:
                raise ValueError
        except (OSError, ValueError, KeyError, TypeError):
            raise SystemExit(f"error: missing, damaged or mismatched creation note. {problem}") from None
        found = self.store.find(self.ed)
        if not found and n["item"] is None:
            raise SystemExit(f"error: no matching item for the creation at {n['when']} (ID unknown). Wait an hour, then look for {self.store.lost(self.ed)} "
                             "on 1Password.com in all vaults, the Archive and Recently Deleted. Before merging the public files, only if the item is absent "
                             "and this is the only creating- folder, run mv ~/.glide-update/creating-* ~/Desktop/ and retry on this Mac. "
                             "A late item can leave two, which the tool detects.")
        if not found or n["item"] not in (None, found[0]["id"]) or n["mldsa65"] != b64(found[1]):
            identity = f"ID {n['item']}" if n["item"] else "different public key"
            raise SystemExit(f"error: no matching item for the creation at {n['when']} ({identity}). {problem}")
        if pending:
            self.save(found[0]["id"])
            os.rename(self.pending, self.done)
            sync_folder(FOLDER)
        return found


def new_keys(store, ask=gh, confirm=input, random=os.urandom, directory=None):
    """Only one run can look for and then create an item on this computer."""
    with only_one(FOLDER):
        try:
            return prepare_keys(store, ask, confirm, random, directory)
        except OSError as e:
            raise SystemExit(f"error: couldn't keep the public files in {e.filename or FOLDER}. {RESOLVE}") from None


def prepare_keys(store, ask, confirm, random, directory):
    program = paired_openssl()
    files = [os.path.join(directory, os.path.basename(KEYS)), os.path.join(directory, "update-keys-check.txt")] if directory else []
    if directory and (not os.path.isdir(directory) or any(map(os.path.lexists, files))):
        raise SystemExit(f"error: {directory} must be a folder without {' and '.join(map(os.path.basename, files))}")
    version, history, waiting = key_history(ask)
    published = [k for _, k in history]
    known = {**waiting, **{e: p for keys in published for e, p in keys if p}}
    own, found, new = store.signers(), [], []
    expected = {"creating-" + ed.hex() for _, ed in own}
    for name in os.listdir(FOLDER):
        if name.startswith("creating-") and name not in expected:
            raise SystemExit(f"error: unfinished creation for another key in {FOLDER}/{name}. {RESOLVE}")
    digest = lambda key: hashlib.sha256(key).hexdigest()
    for name, ed in own:
        item, e = Creation(store, ed).find(), b64(ed)
        if known.get(e) and not item:
            raise SystemExit(f"error: the ML-DSA-65 key of “{name}” is gone, and a release or main has its public half already. No new one is made: every copy that knows the old one would refuse it.\n"
                             f"Looked for: {store.lost(ed)}.\nLook in the other vaults, the archive and what was deleted, and put it back. "
                             "If it can't be found, this pair is lost (docs/RELEASING.md, “If a pair is lost or leaks”).")
        if known.get(e) and digest(item[1]) != known[e]:
            raise SystemExit(f"error: the ML-DSA-65 key of “{name}” is not the one in the release or on main. Nothing was changed. Looked at: {store.lost(ed)}")
        found.append(item)
        new.append((e, digest(item[1]) if item else f"new for {e}"))
    change = continuity(published, new)
    if change.startswith("refused"):
        raise SystemExit(f"error: these keys can't follow those of {version} ({change.removeprefix('refused: ')}). Nothing was made.\nIn {version}:\n"
                         + "".join(f"  {e}\n" for e, _ in published[-1]) + f"Yours:\n{key_lines(own)}")

    print(f"The newest release is {version}. Its key file is the one at its tag and in {RECORD}.\n")
    print({"same": "The next release keeps the two signers.", "spare": "The next release gets another spare.",
           "promoted": "In the next release the spare moves up and signs.", "by hand": "THE NEXT RELEASE STARTS ANEW with two new signers."}[change])
    for (name, ed), item in zip(own, found):
        print(f"  {name} {b64(ed)}: " + (f"has its ML-DSA-65 key (“{item[0]['title']}”)" if item else "GETS A NEW ML-DSA-65 KEY"))
    away = [i for i, (_, keys) in enumerate(history, 1) if new[0][0] not in [e for e, _ in keys]]
    word = "yes"
    if away:
        print("\nThese copies don't know the key that will sign, so they can't take the new list:")
        for i in away:
            print("  " + copies(history, i))
        word = ALL if change == "by hand" else SOME
    count = found.count(None)
    print(f"\nThis {f'makes {count} new item' + 's' * (count > 1) if count else 'makes nothing new'} and reads both ML-DSA-65 private keys once, to prove that they fit.")
    if count:
        print("If you tried before, check that this Mac still has your ~/.glide-update notes before going on.")
    if confirm(f"Use {store.destination()}? Type “{word}”: ").strip() != word:
        raise SystemExit("nothing was made")

    pairs, proof = [], ""
    for (name, ed), item in zip(own, found):
        seed = None
        if not item:
            if store.find(ed):
                raise SystemExit("error: there is an item now that wasn't there before. Is this running twice? Run it again")
            seed = random(32)
            item = Creation(store, ed).make(made_public(program, seed), seed)
        kept = store.seed(item)
        if seed not in (None, kept) or made_public(program, kept) != item[1]:
            raise SystemExit(f"error: the private key that was read back isn't the one of “{name}”. Don't use this item: {store.lost(ed)}")
        pairs.append((name, ed, item[1]))
        try:
            proof += f"{b64(ed)} {b64(ml_sign(program, kept, ed, PAIR_CONTEXT))}\n"
        except (OSError, ValueError, subprocess.SubprocessError):
            raise SystemExit("error: OpenSSL made no proof. The keys are there: run the same command again") from None
    keys = "".join(f"{n} {b64(e)} {b64(m)}\n" for n, e, m in pairs)
    final = key_set(keys.encode(), "that was made")
    if read_pairs(keys.encode()) != pairs or continuity(published, final) != change or not check_proofs(proof.encode(), pairs, paired_verify(program)):
        raise SystemExit("error: the public files don't fit together. Use nothing of this")
    print(f"\nAll of this is public. The lines of {KEYS}:\n\n{keys}\npackaging/update-keys-check.txt:\n\n{proof}")
    if final != published[-1]:
        print(f"The new last line of {RECORD}, with the version of the next release:\n\n{record_line(len(history) + 1, 'X.Y.Z', final)}")
    for path, text in zip(files, (keys, proof)):
        with open(path, "x", encoding="ascii", newline="\n") as f:
            f.write(text)
        print(f"Also in {path}")
    return keys, proof


class Rehearsal(OnePassword):
    TAG = "glide-update-rehearsal"
    TITLE = "Glide rehearsal, worthless, delete me: "

    def retry(self, ed):
        return f"Another rehearsal makes another item. Delete every rehearsal item tagged {self.TAG}, including {self.title(ed)}."


def rehearse(store, confirm=input, random=os.urandom):
    """One item with a worthless key goes the way of the real ones: is 1Password as `OnePassword` expects it?"""
    program = paired_openssl()
    if confirm(f"Make one worthless item in {store.destination()} and read it back? Type “yes”: ").strip() != "yes":
        raise SystemExit("nothing was made")
    ed, seed = random(32), random(32)
    if store.find(ed):
        raise SystemExit("error: 1Password shows an item that can't be there")
    item = store.create(ed, made_public(program, seed), seed)
    if store.seed(item) != seed:
        raise SystemExit(f"error: 1Password gave back another private key. Don't make real keys. The item is {store.lost(ed)}")
    print(f"1Password works as expected. Delete every rehearsal item, including {store.lost(ed)}.")


# --- a release whose list has two signatures, and publishing -------------------------------------------

PROOF = "packaging/update-keys-check.txt"
CHECKER = "update-check.yml"
FOLDER = os.path.join(os.path.expanduser("~"), ".glide-update")  # what was signed here, and what was in its place before. All of it is public
LATEST = f"https://github.com/{REPO}/releases/latest/download/"
OLD_READER = ("1.1.1", "d070b9e99a33162eda01098f6c817248c539e568")  # the last version whose program can't say what it makes of a list, and its commit


def same_pairs(found, own, where):
    """As `same_keys`. `own` None: there is no list of one's own to compare with."""
    if own is not None and found != own:
        short = lambda pairs: "".join(f"  {n} {b64(e)} {hashlib.sha256(m).hexdigest()}\n" for n, e, m in pairs)
        raise SystemExit(f"error: the keys in {where} are not yours. Sign and publish nothing.\nThere (with the SHA-256 of the ML-DSA-65 key):\n{short(found)}Yours:\n{short(own)}")


def write(path, data, *, sync=False):
    with open(path, "wb") as f:
        f.write(data)
        if sync:
            f.flush()
            os.fsync(f.fileno())


@contextlib.contextmanager
def only_one(folder):
    """One writer for the signing and key creation records on this computer."""
    import fcntl
    os.makedirs(folder, exist_ok=True)
    with open(os.path.join(folder, "lock"), "w") as f:
        try:
            fcntl.flock(f, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise SystemExit("error: another of these commands is still running on this computer") from None
        yield


def release_of(t):
    """The release that belongs to a tag, a draft too. GitHub lets several drafts have the same tag."""
    found = [r for r in json.loads(t.api("releases?per_page=100")) if r["tag_name"] == t.tag]
    if len(found) != 1:
        raise SystemExit(f"error: GitHub has {len(found)} releases for {t.tag}, not one")
    return found[0]


def identity(release):
    return release["id"], release["draft"], release["prerelease"], sorted((a["id"], a["name"], a["size"], a.get("digest"), a["state"], a["updated_at"]) for a in release["assets"])


class Release:
    """The release of a `Tag` and all that its lists depend on, looked at once. It only reads, and anything that isn't
    as it must be ends in an error. A release has one list for every key set there ever was, each under its own name. A
    set that knows the signer gets the new list. Any other keeps the last one that it can read, out of the release before
    (`carried`): its copies install that older version first, which asks for the next name."""
    def __init__(self, t, directory, program):
        self.t, self.directory, self.program = t, directory, program
        self.pairs, self.signer, self.verify = read_pairs(t.keys), t.set[0][0], paired_verify(program)
        if not t.single and not check_proofs(t.content(PROOF), self.pairs, self.verify):
            raise SystemExit(f"error: {PROOF} at {t.tag} doesn't show that these pairs belong together")
        self.newest, published, past = last_release(t.ask)
        self.before, self.here = json.loads(t.api(f"releases/tags/v{self.newest}")), release_of(t)
        self.draft = self.here["draft"]
        if self.here["prerelease"]:
            raise SystemExit(f"error: {t.tag} is marked as a pre-release, which no Glide is offered")
        if self.draft and not version_key(self.newest) < version_key(t.version):
            raise SystemExit(f"error: v{self.newest} is out already, so {t.tag} is not a new version")
        if not self.draft and self.here["id"] != self.before["id"]:
            raise SystemExit(f"error: v{self.newest} is newer than {t.tag}: only the newest release gets a new list")

        # Tags through 1.1.1 have no record, even when their list is renewed today.
        record = (record_line(1, "1.0.0", [(k, None) for _, k in LEGACY]).encode()
                  if version_key(t.version) <= version_key(OLD_READER[0]) else t.content(RECORD))
        self.record, known = history_after(record, self.newest, published, past)
        self.known = len(known)
        change = "same" if t.set == published else continuity([k for _, k in self.record[:self.known]], t.set)
        if change.startswith("refused"):
            raise SystemExit(f"error: the keys in {t.tag} can't follow those of v{self.newest} ({change.removeprefix('refused: ')}). Sign and publish nothing")
        if len(self.record) > self.known and self.record[-1][0] != t.version:
            raise SystemExit(f"error: change the new line of {RECORD} from {self.record[-1][0]} to {t.version}, the version being released")
        if len(self.record) != self.known + (t.set != published) or self.record[-1][1] != t.set:
            raise SystemExit(f"error: the last line of {RECORD} at {t.tag} must be its key set, and the only new one")
        strange = [a["name"] for a in self.here["assets"] if a["name"].startswith("glide-update") and a["name"] not in self.names()]
        if strange:
            raise SystemExit(f"error: {t.tag} has a list that no key set reads: {strange[0]!r}. Delete it")

        for system in RELEASED:
            self.zip(self.here, t.tag, t.sha, system, directory)
        self.last, self.carried = {}, {}
        for i, (_, keys) in enumerate(self.record[:self.known], 1):
            try:
                data = self.asset(self.before, list_name(i))
                if data is None:
                    raise Refused("missing")
                self.last[i] = data, self.read_as(i, data)
            except Refused as e:
                print(f"warning: {list_name(i)} in v{self.newest} is no list that its copies take ({e})")
        for i, (_, keys) in enumerate(self.record, 1):
            if self.signer not in [e for e, _ in keys]:
                if i not in self.last:
                    raise SystemExit(f"error: {copies(self.record, i)} need the {list_name(i)} of v{self.newest} as it was. Put it back first: "
                                     "it is in the folder of the last signing, under “last” or “new”")
                self.carried[i] = self.last[i]
                self.still_there(self.last[i][1])

    def names(self):
        return [list_name(i) for i in range(1, len(self.record) + 1)]

    def asset(self, release, name):
        """The bytes of one file, or None: it isn't there, or its upload broke off."""
        found = [a for a in release["assets"] if a["name"] == name and a["state"] == "uploaded"]
        if not found:
            return None
        data = self.t.api(f"releases/assets/{found[0]['id']}", "-H", "Accept: application/octet-stream")
        if len(data) != found[0]["size"] or (found[0].get("digest") or "sha256:" + hashlib.sha256(data).hexdigest()) != "sha256:" + hashlib.sha256(data).hexdigest():
            raise SystemExit(f"error: GitHub gave something else than {name}. Run it again")
        return data

    def zip(self, release, tag, sha, system, directory):
        name = NAMES[system].format(tag[1:])
        data = self.asset(release, name)
        if data is None:
            raise SystemExit(f"error: {tag} has no {name}")
        write(os.path.join(directory, name), data)
        attested(os.path.join(directory, name), tag, sha, self.t.ask)

    def read_as(self, i, data):
        """A list as the copies with the key set number `i` read it. The record has only the hashes of their ML-DSA-65
        keys. The key itself is in the key file of the version in the list, which the signer's Ed25519 key vouches for here."""
        keys = dict(self.record[i - 1][1])
        signer = lambda sig, msg: next((e for e in keys if self.verify(base64.b64decode(e), sig, msg)), None)
        if i == 1:
            return open_list(data, signer)
        header, inner = ML_HEADER.fullmatch(data[:ML_LINE]), data[ML_LINE:]
        if not header:
            raise Refused("format")
        found = open_list(inner, signer)
        file = self.t.api(f"contents/{KEYS}?ref=refs/tags/v{found['version']}", "-H", "Accept: application/vnd.github.raw+json")
        for _, e, m in read_pairs(file):
            if b64(e) == found["key"] and hashlib.sha256(m).hexdigest() == keys[b64(e)] and self.verify(m, base64.b64decode(header[1]), inner, LIST_CONTEXT):
                return found
        raise Refused("signature")

    def still_there(self, found):
        """The older release that a carried list leads to. Its copies have no other way."""
        tag = f"v{found['version']}"
        old = self.before if found["version"] == self.newest else json.loads(self.t.api(f"releases/tags/{tag}"))
        files = {a["name"]: a for a in old["assets"] if a["state"] == "uploaded"}
        for f in found["files"].values():
            a = files.get(f["name"], {"size": 0})
            if a["size"] != f["size"] or (a.get("digest") or "sha256:" + f["sha256"]) != "sha256:" + f["sha256"]:
                raise SystemExit(f"error: {f['name']} in {tag} is gone or another file, and older copies need it to get to {self.t.tag}")

    def who(self):
        """(what to say about the copies that don't take the new list, the sentence to type if some never get this version by themselves)"""
        text, stuck = "", 0
        for i in self.carried:
            way, at = [], i
            while at in self.carried:
                way.append(self.carried[at][1]["version"])
                on = max(k for k, (v, _) in enumerate(self.record, 1) if version_key(v) <= version_key(way[-1]))
                if on <= at:
                    break
                at = on
            stuck += at in self.carried
            text += f"  {copies(self.record, i)}: " + ("NEVER BY THEMSELVES. Install it there by hand" if at in self.carried else f"after {', then '.join(way)}") + "\n"
        return text and f"These copies don't know the key that signs {self.t.tag}. They get it so:\n{text}", stuck and (ALL if stuck == len(self.record) - 1 else SOME)

    def payload(self, number=None, date=None):
        return make(self.directory, self.t.text("CHANGELOG.md"), self.t.version, number or int(time.time()), date or today())

    def sign(self, payload, private):
        """The files of this release. `private`: both halves of the first pair. Both signatures, or an error and nothing."""
        try:
            inner = wrap(payload, _pkeyutl(self.program, private[0], message(payload), None).stdout)
            outer = wrap_paired(inner, _pkeyutl(self.program, private[1], inner, LIST_CONTEXT).stdout)
        except (OSError, ValueError, Refused, subprocess.SubprocessError):
            raise SystemExit("error: not signed: openssl didn't make both signatures") from None
        return {name: self.carried[i][0] if i in self.carried else inner if i == 1 else outer for i, name in enumerate(self.names(), 1)}

    def check(self, lists):
        """Every copy takes its list, as far as it can take one, and all of them say what is really in this release."""
        t, same = self.t, None
        if set(lists) != set(self.names()):
            raise SystemExit(f"error: {t.tag} needs {' and '.join(self.names())}, all or none. There: {sorted(lists)}")
        for i, name in enumerate(self.names(), 1):
            data = lists[name]
            if i in self.carried:
                if data != self.carried[i][0]:
                    raise SystemExit(f"error: {name} must stay as it is in v{self.newest}: its copies don't know the key that signs {t.tag}")
                continue
            keys = [base64.b64decode(e) for e, _ in self.record[0][1]]
            try:
                if i == 1:
                    found, inner = open_list(data, lambda sig, msg: next((b64(k) for k in keys if self.verify(k, sig, msg)), None)), data
                else:
                    found, inner = open_paired(data, self.pairs, self.verify), data[ML_LINE:]
                decide(found, t.version, 0, "", int(time.time()))
            except Refused as e:
                raise SystemExit(f"error: the apps would refuse {name} ({e}): was it the right key?") from None
            if found["key"] != self.signer:
                raise SystemExit(f"error: {name} is signed with another key than the first one of {t.tag}. Every Glide that sees it stops taking lists of the first one")
            if same not in (None, inner):
                raise SystemExit(f"error: {name} doesn't have the same list in it as the others")
            same = inner
        if same.partition(b"\n")[2] != self.payload(found["number"], found["date"]):
            raise SystemExit(f"error: the lists don't say what is in {t.tag}: was it built again after signing? Use a new version number for changes")
        for i, (data, old) in self.last.items():
            if old["key"] == self.signer and data[ML_LINE if i > 1 else 0:] != same and old["number"] >= found["number"]:
                raise SystemExit(f"error: this key signed {list_name(i)} in v{self.newest} at the same time or later. Is the clock right?")

    def sum(self, lists):
        """One number for this commit, the release before and every byte that copies take from this one."""
        files = {n: hashlib.sha256(d).hexdigest() for n, d in lists.items()}
        files.update((n, sha256_file(os.path.join(self.directory, n))) for n in (NAMES[s].format(self.t.version) for s in RELEASED))
        return hashlib.sha256(json.dumps([self.t.tag, self.t.sha, self.newest, files], sort_keys=True).encode()).hexdigest()

    def upload(self, lists, place):
        """One file after the other, each looked at again. gh deletes the old one first, so a file can be missing when this
        breaks off. The next run finds what is in `place` and goes on with it."""
        t = self.t
        there = lambda name: self.asset(json.loads(t.api(f"releases/{self.here['id']}")), name)
        for name, data in sorted(lists.items()):
            if there(name) != data:
                t.ask("release", "upload", t.tag, os.path.join(place, "new", name), "--repo", REPO, "--clobber")
                if there(name) != data:
                    raise SystemExit(f"error: {name} in {t.tag} isn't what was uploaded. Is somebody else signing too? Run the same command again")


def keep(r, lists, folder):
    """The new lists and those that are in their place now, before anything is uploaded."""
    number = open_list(lists[r.names()[-1]][ML_LINE:], lambda *_: "any")["number"]
    place, final = tempfile.mkdtemp(dir=folder), os.path.join(folder, f"{r.t.tag}-{number}")
    for name in ("new", "last"):
        os.mkdir(os.path.join(place, name))
    for name in r.names():
        write(os.path.join(place, "new", name), lists[name], sync=True)
        old = r.asset(r.here, name)
        if old is not None:
            write(os.path.join(place, "last", name), old, sync=True)
    if not r.draft:
        write(os.path.join(place, "renewal"), b"", sync=True)
    for child in ("new", "last"):
        sync_folder(os.path.join(place, child))
    sync_folder(place)
    os.rename(place, final)
    sync_folder(folder)
    return final


def mark_done(place):
    write(os.path.join(place, "done"), b"", sync=True)
    sync_folder(place)


def kept(r, folder):
    """(folder, lists, finished) of the last signing for this release on this computer, if its lists still are the right ones."""
    found = [int(n.rpartition("-")[2]) for n in os.listdir(folder) if re.fullmatch(re.escape(r.t.tag) + "-[0-9]+", n)]
    if not found:
        return None
    place, lists = os.path.join(folder, f"{r.t.tag}-{max(found)}"), {}
    there = lambda *name: os.path.exists(os.path.join(place, *name))
    for name in r.names():
        if there("new", name):
            with open(os.path.join(place, "new", name), "rb") as f:
                lists[name] = f.read()
    try:
        r.check(lists)
    except SystemExit as e:
        if r.draft:
            raise SystemExit(f"error: the lists signed for {r.t.tag} in {place} no longer fit ({e}). Use a new version number") from None
        print(f"The lists in {place} don't belong to {r.t.tag} as it is now, so they aren't used ({str(e).removeprefix('error: ')}).")
        return None
    return place, lists, there("done") or (not there("renewal") and time.time() - max(found) > 7 * 86400)


def release_paired(t, store, upload, confirm, folder, web=None):
    """`release` for a tag with pairs. It asks for no private key before everything is checked and confirmed."""
    program = paired_openssl()
    with only_one(folder), tempfile.TemporaryDirectory() as d:
        r = Release(t, d, program)
        own = store.pairs()
        same_pairs(r.pairs, own, t.tag)
        if own:
            print(f"The keys in {t.tag} are yours.")
        if r.here.get("immutable"):
            raise SystemExit(f"error: GitHub lets nobody change {t.tag} any more. A new list takes a new release")
        place, lists, finished = kept(r, folder) or (None, None, True)
        complete = lists and all(r.asset(r.here, n) == x for n, x in lists.items())
        if complete and finished and r.draft:
            print(f"{t.tag} has the lists that you signed already. Nothing is signed again.")
        elif lists and not (complete and finished):
            print(f"Going on with the lists that you signed already ({place}). Nothing is signed again.")
        else:
            # Another computer may have signed it. Renew the date and number only.
            previous = r.asset(r.here, r.names()[-1])
            if previous:
                try:
                    old = open_paired(previous, r.pairs, r.verify)
                except Refused:
                    pass  # an interrupted upload may have left no usable list
                else:
                    if previous[ML_LINE:].partition(b"\n")[2] != r.payload(old["number"], old["date"]):
                        raise SystemExit(f"error: {t.tag} changed after signing. Use a new version number")
            payload = r.payload()
            print(f"\n{payload.decode()}\n{t.tag} is commit {t.sha}, on main:\n  {t.headline()}\n")
            text, sentence = r.who()
            print(text)
            if sentence and confirm(f"Some copies never get this version by themselves. Type “{sentence}”: ").strip() != sentence:
                raise SystemExit("not signed")
            if confirm(f"Every Glide will offer this version. Sign it? Type {t.version}: ").strip() != t.version:
                raise SystemExit("not signed")
            lists = r.sign(payload, store.private())
            r.check(lists)
            place = keep(r, lists, folder)
        if not upload:
            for name, data in lists.items():
                write(name, data)
            print(f"{', '.join(sorted(lists))}: signed, in this folder.")
            return
        r.upload(lists, place)
        print(f"{', '.join(sorted(lists))}: signed with the first pair, in {t.tag}.")
        if r.draft:
            print(f"Now: python3 -I glide_update.py publish {t.tag}")
        else:
            is_served(t, lists, web or served, time.sleep)
        # A renewal is finished only when the public URLs serve it. A retry uses the same signatures.
        mark_done(place)


def served(name):
    """What everybody gets under this name, or None."""
    r = subprocess.run(["curl", "-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "60", "-A", "Glide", LATEST + name], stdout=subprocess.PIPE)
    return None if r.returncode else r.stdout


def is_served(t, lists, web, wait=time.sleep):
    for name, data in sorted(lists.items()):
        for _ in range(6):
            if web(name) == data:
                break
            wait(10)
        else:
            raise SystemExit(f"error: {t.tag} is out, but {LATEST + name} isn't its list. Wait a minute and check again without a key: "
                             f"python3 -I glide_update.py publish {t.tag}")
        print(f"{LATEST + name}: is the one in {t.tag}")


def look(t, directory):
    """(release, its lists), if all of it is right as it is now."""
    r = Release(t, directory, openssl() if t.single else paired_openssl())
    lists = {name: r.asset(r.here, name) for name in r.names()}
    gone = [name for name, data in lists.items() if data is None]
    if gone:
        raise SystemExit(f"error: {t.tag} has no {' and no '.join(gone)}. Sign it first (docs/RELEASING.md, “With every release”)")
    r.check(lists)
    return r, lists


def checked(r, lists, wait):
    """Waits until GitHub's machines have started the finished programs with exactly these files, and starts that if
    nobody did. The number of these files is in the title of the run, which GitHub writes before any job begins, and
    the run fails if it finds other files. So nothing that a job says is needed here."""
    t, total = r.t, r.sum(lists)
    known = None
    for _ in range(270):
        runs = [x for x in json.loads(t.api(f"actions/workflows/{CHECKER}/runs?event=workflow_dispatch&head_sha={t.sha}&per_page=100"))["workflow_runs"]
                if (x["path"].partition("@")[0], x["event"], x["head_sha"], x["head_branch"], x["repository"]["full_name"], x["display_title"])
                == (f".github/workflows/{CHECKER}", "workflow_dispatch", t.sha, t.tag, REPO, f"Update check {t.tag} {total}")]
        over = {x["id"]: x for x in runs if x["status"] == "completed"}
        if any(x["conclusion"] == "success" for x in over.values()):
            return print("The finished programs were tried with these files, on a Mac and on Windows.")
        if known is not None and set(over) - known:
            raise SystemExit(f"error: the check of the finished programs failed: {over[max(over)]['html_url']}\nPublish nothing before you know why")
        if known is None:
            known = set(over)
            if len(over) == len(runs):
                t.ask("workflow", "run", CHECKER, "--repo", REPO, "--ref", t.tag, "-f", f"files={total}")
            print(f"Waiting for the check of the finished programs: https://github.com/{REPO}/actions/workflows/{CHECKER}")
        wait(20)
    raise SystemExit("error: the check isn't over yet. Run the same command again later: it goes on waiting")


def publish(tag, ask=gh, confirm=input, folder=None, web=served, wait=time.sleep):
    """Instead of the click on GitHub. A draft can change after it was signed, so everything is looked at once more:
    before and after the finished programs were tried, and again right before it goes out."""
    with only_one(folder or FOLDER):
        with tempfile.TemporaryDirectory() as d:
            r, lists = look(Tag(tag, ask), d)
            total = r.sum(lists)
            if not r.draft:
                print(f"{tag} is out already.")
                is_served(r.t, lists, web, wait)
                # Another Mac may have renewed it. Finish only the exact lists we just saw served.
                local = None if r.t.single else kept(r, folder or FOLDER)
                if local and not local[2] and local[1] == lists:
                    mark_done(local[0])
                return
            print(f"{tag} is commit {r.t.sha}, on main:\n  {r.t.headline()}\nIts downloads and {', '.join(sorted(lists))} are right.")
            print("Signing approved this version. Signed-in readers can download the check’s artifact before publication. For a fix, use a new version number.")
            checked(r, lists, wait)
        text, sentence = r.who()
        print(text)
        if sentence and confirm(f"Some copies never get this version by themselves. Type “{sentence}”: ").strip() != sentence:
            raise SystemExit("not published")
        if confirm(f"Publish it for everybody? Type {tag[1:]}: ").strip() != tag[1:]:
            raise SystemExit("not published")
        with tempfile.TemporaryDirectory() as d:
            again, same = look(Tag(tag, ask), d)
            if again.sum(same) != total or not identity(r.here) == identity(release_of(again.t)):
                raise SystemExit(f"error: {tag} has changed since the check. This command stopped before requesting publication. Find out who changed it")
        path = f"releases/{r.here['id']}"
        try:
            ask("api", "--method", "PATCH", f"repos/{REPO}/{path}", "-F", "draft=false", "-f", "make_latest=true")
        except (SystemExit, OSError, KeyboardInterrupt):
            # A lost reply says nothing about what GitHub did. Never repeat the write here.
            try:
                current = json.loads(r.t.api(path))
                if current["id"] != r.here["id"] or current["tag_name"] != tag or type(current["draft"]) is not bool:
                    raise ValueError
            except (SystemExit, OSError, ValueError, TypeError, KeyError):
                raise SystemExit(f"error: GitHub may have published {tag}. Couldn't check its status. Check the release before retrying publish") from None
            if current["draft"]:
                raise SystemExit(f"error: GitHub still shows {tag} as a draft. Check it before retrying publish") from None
            print("The publish request reported an error, but GitHub now shows the release as published.")
        print(f"{tag} is out.")
        is_served(r.t, lists, web, wait)


# --- the finished programs, on GitHub's machines (update-check.yml) -------------------------------------

def answer(keys, number, **more):
    """What `--check-update-list` of a program with this key file must say."""
    entries = read_pairs(keys) or [(n, k, None) for n, k in read_keys(keys)]
    return {"file": list_name(number), "keys": [{"name": n, "ed25519": b64(e), "mldsa65": m and b64(m)} for n, e, m in entries], **more}


def hand_over(tag, commit, total, directory, ask=gh):
    """The one job that may see the draft: looks at it as `publish` does, and puts what the others need into a folder.
    `total`: the files that `publish` has seen."""
    place = lambda *name: os.path.join(directory, *name)
    for name in ("new", "before", "old", "lists"):
        os.makedirs(place(name))
    t = Tag(tag, ask, commit)
    r, lists = look(t, place("new"))
    if r.sum(lists) != total:
        raise SystemExit(f"error: {tag} has other files than those that were to be checked")
    for name, data in lists.items():
        write(place("lists", name), data)
    own, new = r.names()[-1], len(r.record)
    says = {"version": t.version, "signer": r.signer}
    runs = [["new", None, answer(t.keys, new)], ["new", own, answer(t.keys, new, result="current", **says)]]
    if not t.single:
        runs.append(["new", FILE_NAME, answer(t.keys, new, result="format")])
    if version_key(r.newest) > version_key(OLD_READER[0]):
        sha = t.api(f"commits/refs/tags/v{r.newest}", "--jq", ".sha").decode().strip()
        for system in RELEASED:
            r.zip(r.before, f"v{r.newest}", sha, system, place("before"))
        keys = t.api(f"contents/{KEYS}?ref={sha}", "-H", "Accept: application/vnd.github.raw+json")
        old = r.carried[r.known][1] if r.known in r.carried else {"version": t.version, "key": r.signer}
        runs.append(["before", list_name(r.known), answer(keys, r.known, result="current" if old["version"] == r.newest else "newer", version=old["version"], signer=old["key"])])
    write(place("old", "glide_update.py"), t.api(f"contents/tools/glide_update.py?ref={OLD_READER[1]}", "-H", "Accept: application/vnd.github.raw+json"))
    write(place("old", "update-keys.txt"), packaged_keys(f"v{OLD_READER[0]}", OLD_READER[1], ask))
    write(place("expected.json"), json.dumps({"runs": runs, "old": r.carried[1][1]["version"] if 1 in r.carried else t.version}).encode())
    with open(os.path.abspath(__file__), "rb") as f:
        write(place("glide_update.py"), f.read())


def unpack(path, directory, system):
    """The program in a download."""
    if system == "darwin":
        with open(path, "rb") as f:
            wrong = mac_zip(f.read())
        if wrong:
            raise SystemExit(f"error: {os.path.basename(path)}: {wrong}")
        subprocess.run(["/usr/bin/ditto", "-x", "-k", path, directory], check=True)
        return os.path.join(directory, "Glide.app", "Contents", "MacOS", "Glide")
    with zipfile.ZipFile(path) as z:
        if not all(MEMBER.fullmatch(n) for n in z.namelist()):
            raise SystemExit(f"error: {os.path.basename(path)} has a strange name in it")
        z.extractall(directory)
    return os.path.join(directory, "Glide.exe")


def try_program(program, path, want):
    """Starts a finished Glide, which prints its keys and what it makes of a list, and does nothing else."""
    env = {k: v for k, v in os.environ.items() if not k.startswith("GLIDE_")}
    r = subprocess.run([program, "--check-update-list", *([path] if path else [])], env=env, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, timeout=180)
    try:
        said = json.loads(r.stdout)
    except ValueError:
        said = r.stdout[:200]
    good = want.get("result") in (None, "current", "newer")
    if said != want or (r.returncode == 0) != good:
        raise SystemExit(f"error: {os.path.basename(program)} says {said!r} and ends with {r.returncode}, about {path and os.path.basename(path)}. It should say {want!r}")
    print(f"{os.path.basename(program)}, {path and os.path.basename(path) or 'its keys'}: {want.get('result', 'right')}")


def programs(directory, system=sys.platform):
    """The jobs without any rights: what do the finished programs of this system say? On Linux: the reader of 1.1.1."""
    with open(os.path.join(directory, "expected.json"), encoding="utf-8") as f:
        expected = json.load(f)
    if system == "linux":
        import importlib.util
        spec = importlib.util.spec_from_file_location("old_reader", os.path.join(directory, "old", "glide_update.py"))
        old = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(old)
        with open(os.path.join(directory, "old", "update-keys.txt"), "rb") as f, open(os.path.join(directory, "lists", FILE_NAME), "rb") as g:
            keys, data = old.read_keys(f.read()), g.read()
        try:
            memory = old.Memory([n for n, _ in keys])
            said = memory.look(data, old.openssl_verify(keys), OLD_READER[0], int(time.time())), old.parse(data.partition(b"\n")[2])["version"]
        except old.Refused as e:
            said = str(e), None
        want = "newer" if expected["old"] != OLD_READER[0] else "current", expected["old"]
        if said != want:
            raise SystemExit(f"error: the reader of {OLD_READER[0]} says {said!r} about {FILE_NAME}, not {want!r}")
        return print(f"The reader of {OLD_READER[0]}, {FILE_NAME}: {said[0]}")
    with tempfile.TemporaryDirectory() as d:
        found = {}
        for where in ("new", "before"):
            end = {"darwin": "-macos-universal.zip", "win32": "-windows-x64.zip"}[system]
            place = os.path.join(directory, where)
            for name in os.listdir(place) if os.path.isdir(place) else []:  # an empty folder doesn't get here
                if name.endswith(end):
                    found[where] = unpack(os.path.join(place, name), os.path.join(d, where), system)
        for where, name, want in expected["runs"]:
            print(where, end=" ", flush=True)
            try_program(found[where], name and os.path.join(directory, "lists", name), want)


# --- the messages of PROTOCOL.md §3.11 -----------------------------------------------------------

HOW = {"itself": 1, "homebrew": 2, "store": 3, "organization": 4, "packages": 5, "hand": 6, "off": 7}
STATES = {"looking": 1, "downloading": 2, "restarting": 3, "current": 4, "unchecked": 16, "download": 17, "in-use": 18, "refused": 19, "room": 20, "went-back": 21}
UPDATE_HOST = b"\x49"


def _str(s):
    b = s.encode()
    return len(b).to_bytes(2, "little") + b


def host_app(how, version):
    return bytes([0x49, how]) + _str(version)


def update_state(state, percent, version):
    return bytes([0x4A, state, percent]) + _str(version)


def decode_message(m):
    """HostApp / UpdateState -> (kind, fields). Raises ValueError."""
    at = {0x49: 2, 0x4A: 3}.get(m[0])
    if at is None or len(m) < at + 2 or len(m) < at + 2 + int.from_bytes(m[at:at + 2], "little"):
        raise ValueError("not an update message, or cut off")
    version = m[at + 2:at + 2 + int.from_bytes(m[at:at + 2], "little")].decode("utf-8", "replace")
    return ("app", (m[1], version)) if m[0] == 0x49 else ("state", (m[1], m[2], version))


MESSAGES = [
    ("HostAppItself", host_app(1, "1.2.3")),
    ("HostAppStore", host_app(3, "1.0.0-rc.1")),
    ("UpdateHost", UPDATE_HOST),
    ("UpdateStateLooking", update_state(1, 0, "")),
    ("UpdateStateDownloading", update_state(2, 40, "1.3.0")),
    ("UpdateStateInUse", update_state(18, 0, "1.3.0")),
]


# --- test vectors --------------------------------------------------------------------------------

def vectors(program=None):
    from cryptography.hazmat.primitives import serialization
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
    from cryptography.exceptions import InvalidSignature
    key = lambda n: Ed25519PrivateKey.from_private_bytes(hashlib.sha256(f"glide update test key {n}".encode()).digest())
    raw = lambda k: k.public_key().public_bytes(serialization.Encoding.Raw, serialization.PublicFormat.Raw)
    current, spare, other = key("current"), key("spare"), key("other")
    keys = [("current", raw(current)), ("spare", raw(spare))]
    T = 1_800_000_000

    def verify(signature, msg):
        for n, k in keys:
            try:
                Ed25519PublicKey.from_public_bytes(k).verify(signature, msg)
                return n
            except InvalidSignature:
                pass
        return None

    def body(version="1.2.0", number=T, **more):
        h = lambda s: hashlib.sha256(s.encode()).hexdigest()
        o = {"type": "glide-update", "version": version, "date": "2027-01-15", "number": number, "files": [
            {"for": "macos-universal", "name": f"Glide-{version}-macos-universal.zip", "size": 6800000, "sha256": h("mac")},
            {"for": "windows-x64", "name": f"Glide-{version}-windows-x64.zip", "size": 5400000, "sha256": h("win"),
             "contents": [{"name": "Glide.exe", "size": 13000000, "sha256": h("exe")}, {"name": "README.txt", "size": 900, "sha256": h("readme")}]}],
            "notes": [{"kind": "new", "text": "Glide updates itself."}, {"kind": "fixed", "text": "A “quoted” name."}]}
        o.update(more)
        return o
    enc = lambda o: (json.dumps(o, ensure_ascii=False) + "\n").encode()
    sign = lambda p, k=current: wrap(p, k.sign(message(p)))
    out = []

    def case(name, data, running="1.1.0", seen_number=0, seen_version="", now=T + 86400):
        try:
            found = open_list(data, verify)
            result = decide(found, running, seen_number, seen_version, now)
        except Refused as e:
            found, result = None, str(e)
        c = {"name": name, "data": base64.b64encode(data).decode(), "running": running, "seen_number": seen_number,
             "seen_version": seen_version, "now": now, "result": result}
        if found and result == "newer":
            c.update(version=found["version"], date=found["date"], number=found["number"], notes=found["notes"],
                     names={k: f["name"] for k, f in sorted(found["files"].items())})
        out.append(c)

    def changed(f, **b):
        o = body(**b)
        f(o)
        return sign(enc(o))
    good = sign(enc(body()))
    case("a newer version", good)
    case("signed with the spare key", sign(enc(body()), spare))
    case("signed with another key", sign(enc(body()), other))
    case("the running version", good, running="1.2.0")
    case("a version after the released one", good, running="1.3.0")
    case("the candidate of this version", good, running="1.2.0-rc.1")
    case("1.10 is newer than 1.9", sign(enc(body("1.10.0"))), running="1.9.9")
    case("the list seen last", good, seen_number=T, seen_version="1.2.0")
    case("a list behind the last one", good, seen_number=T + 1, seen_version="1.2.0")
    case("a version behind the last one", good, seen_version="1.2.1")
    case("nothing newer in a list of a year ago", good, running="1.2.0", now=T + MAX_AGE)
    case("nothing newer in an older list", good, running="1.2.0", now=T + MAX_AGE + 1)
    case("something newer in an older list", good, now=T + 3 * MAX_AGE)
    case("this computer's clock is far behind", good, running="1.2.0", now=1000)
    case("signed two days from now", good, now=T - MAX_AHEAD)
    case("signed later than that", good, now=T - MAX_AHEAD - 1)
    case("the highest number there is", sign(enc(body(number=2 ** 53))), seen_version="1.2.0")
    case("one byte changed", good[:-20] + bytes([good[-20] ^ 1]) + good[-19:])
    case("one byte more", good + b" ")
    case("the signature of another list", good.split(b"\n", 1)[0] + b"\n" + enc(body("1.2.1")))
    p = enc(body())
    case("signed without the first line", wrap(p, current.sign(p)))
    case("no signature", p)
    case("empty", b"")
    case("another format", b"glide-update-v2" + good[len(MAGIC):])
    case("a signature that is too short", MAGIC.encode() + b" " + base64.b64encode(b"\1" * 63) + b"\n" + p)
    case("a line end from Windows", good.replace(b"\n", b"\r\n", 1))
    case("not JSON", sign(b"hello\n"))
    case("not an object", sign(b"[]\n"))
    case("not UTF-8", sign(b'{"type":"glide-update\xff"}\n'))
    case("another type", changed(lambda o: o.update(type="glide-other")))
    case("a candidate", changed(lambda o: None, version="1.2.0-rc.1"))
    case("a version with a zero in front", changed(lambda o: None, version="1.02.0"))
    case("a version with two parts", changed(lambda o: None, version="1.2"))
    case("a number that is text", changed(lambda o: o.update(number=str(T))))
    case("a number with a point", changed(lambda o: o.update(number=T + 0.5)))
    case("no number", changed(lambda o: o.pop("number")))
    case("true as a number", changed(lambda o: o.update(number=True)))
    case("a date in words", changed(lambda o: o.update(date="yesterday")))
    case("another version's file", changed(lambda o: o["files"][1].update(name="Glide-1.1.0-windows-x64.zip")))
    case("a path as a name", changed(lambda o: o["files"][0].update(name="../Glide-1.2.0-macos-universal.zip")))
    case("a file that is too large", changed(lambda o: o["files"][0].update(size=MAX_DOWNLOAD + 1)))
    case("an empty file", changed(lambda o: o["files"][0].update(size=0)))
    case("a short hash", changed(lambda o: o["files"][0].update(sha256="ab")))
    case("a hash in capitals", changed(lambda o: o["files"][0].update(sha256="AB" * 32)))
    case("a system twice", changed(lambda o: o["files"].append(dict(o["files"][0]))))
    arm64 = {"for": "macos-arm64", "name": "Glide-1.2.0-macos-arm64.zip", "size": 3400000, "sha256": "ab" * 32}
    case("a Mac download for Apple silicon alone", changed(lambda o: o["files"].__setitem__(0, arm64)))
    case("both downloads for Macs", changed(lambda o: o["files"].insert(0, arm64)))
    case("the other Mac download's name", changed(lambda o: o["files"][0].update(name=arm64["name"])))
    case("no files", changed(lambda o: o.update(files=[])))
    case("a system from later", changed(lambda o: o["files"].append({"for": "windows-arm64", "size": "?"})))
    case("fields from later", changed(lambda o: o.update(channel="stable")))
    case("Windows files without names", changed(lambda o: o["files"][1].pop("contents")))
    case("no Glide.exe", changed(lambda o: o["files"][1]["contents"].pop(0)))
    for bad in ("..\\Glide.exe", "a/b", ".update", "C:x", "", "x.", "NUL ", "a" * 65):
        case(f"a Windows file called {bad[:12]!r}", changed(lambda o: o["files"][1]["contents"][1].update(name=bad)))
    case("a Windows file twice", changed(lambda o: o["files"][1]["contents"][1].update(name="glide.EXE")))
    case("no notes", changed(lambda o: o.pop("notes")))
    case("notes with controls and too much text", changed(lambda o: o.update(notes=[{"kind": "x", "text": "a\u0007b\nc\u202ed" + "é" * 400}])))
    case("too many notes", changed(lambda o: o.update(notes=[{"kind": "new", "text": "a"}] * (MAX_NOTES + 1))))
    case("too long", sign_long(enc(body(notes=[{"kind": "new", "text": "a" * 2000}] * 40)), current))
    # What a computer remembers from one list to the next.
    histories = []

    def history(name, *steps):
        m, done = Memory([n for n, _ in keys]), []
        for data, running, now in steps:
            try:
                result = m.look(data, verify, running, now)
            except Refused as e:
                result = str(e)
            done.append({"data": base64.b64encode(data).decode(), "running": running, "now": now, "result": result, "withdrawn": sorted(m.withdrawn),
                         "seen": {k: {"number": n, "version": v} for k, (n, v) in sorted(m.seen.items())}})
        histories.append({"name": name, "steps": done})
    H = 3600
    at = lambda v, n, k=current: sign(enc(body(v, n)), k)
    history("a mistake is signed, and the spare key puts it right",
            (at("999999.0.0", T + 24 * H), "1.1.0", T), (at("1.3.0", T + 25 * H), "1.1.0", T + 25 * H), (at("1.3.0", T + 25 * H, spare), "1.1.0", T + 25 * H),
            (at("1.4.0", T + 26 * H), "1.1.0", T + 26 * H), (at("1.4.0", T + 27 * H, spare), "1.1.0", T + 27 * H))
    history("a number from far ahead leaves nothing behind", (at("1.2.0", 2 ** 53), "1.1.0", T), (at("1.2.0", T), "1.1.0", T))
    history("one of the spare key's from far ahead withdraws nothing", (at("1.2.0", T + 72 * H, spare), "1.1.0", T), (at("1.2.0", T), "1.1.0", T))
    history("an old list of the spare key withdraws the other one too", (at("1.2.0", T), "1.2.0", T), (at("1.1.0", T - 2 * MAX_AGE, spare), "1.2.0", T), (at("1.3.0", T + H), "1.2.0", T + H))
    history("the spare key's lists go forward only", (at("1.3.0", T, spare), "1.1.0", T), (at("1.2.0", T + H, spare), "1.1.0", T + H), (at("1.3.0", T - H, spare), "1.1.0", T + H))
    history("the key in use doesn't withdraw the spare", (at("1.2.0", T), "1.1.0", T), (at("1.1.5", T - H, spare), "1.1.0", T + H))
    files = []
    for name, data in key_files(*(base64.b64encode(raw(k)).decode() for k in (current, spare, other))):
        try:
            found = read_keys(data)
        except SystemExit:
            found = []
        files.append({"name": name, "data": base64.b64encode(data).decode(), "keys": [base64.b64encode(k).decode() for _, k in found]})
    zips = [{"name": n, "data": base64.b64encode(b).decode(), "good": mac_zip(b) is None} for n, b in mac_zips()]
    versions = ["0.9.9", "0.9.10", "0.10.0", "1.0.0-alpha", "1.0.0-alpha.1", "1.0.0-rc.2", "1.0.0-rc.10", "1.0.0", "1.0.1", "2.0.0"]
    assert sorted(versions, key=version_key) == versions
    return {"comment": "Generated by tools/glide_update.py --vectors. The keys are for tests only.",
            "keys": "".join(f"{n} {base64.b64encode(k).decode()}\n" for n, k in keys), "key_files": files, "cases": out, "histories": histories, "mac_zips": zips,
            "paired": paired_vectors(program or paired_openssl(), {"A": current, "B": spare, "C": other, "D": key("later"), "B2": spare}, body, histories, verify, T),
            "messages": [{"name": n, "hex": b.hex()} for n, b in MESSAGES],
            "versions_in_order": versions, "not_versions": ["", "1", "1.2", "1.2.3.4", "01.2.3", "v1.2.3", "1.2.3-", "1.2.x", "1.2.3 "]}


def paired_vectors(program, ed, body, histories, verify_ed, now):
    """All keys here are public test fixtures. A and B keep the original vectors' Ed25519 keys."""
    from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PrivateKey
    seeds = {n: hashlib.sha256(f"glide update test ML-DSA-65 {n}".encode()).digest() for n in ed}
    ml = {n: ml_public(program, seed) for n, seed in seeds.items()}
    for n, seed in seeds.items():
        assert ml[n] == MLDSA65PrivateKey.from_seed_bytes(seed).public_key().public_bytes_raw()
    ids = {n: b64(k.public_key().public_bytes_raw()) for n, k in ed.items()}
    signers = {n: {"ed25519": ids[n], "mldsa65": b64(ml[n])} for n in ed}

    def test_signature(by, msg, context):
        # Reproduce the checked-in bytes. Only this fixture signer can request deterministic mode.
        return _pkeyutl(program, ml_private(seeds[by]), msg, context, "-pkeyopt", "deterministic:1").stdout

    def inner(by, payload):
        return wrap(payload, ed[by].sign(message(payload)))

    def outer(by, old, context=LIST_CONTEXT, over=None):
        return wrap_paired(old, test_signature(by, old if over is None else over, context))

    def encoded(version="1.2.0", number=now):
        return (json.dumps(body(version, number), ensure_ascii=False) + "\n").encode()

    def flip(data, i):
        return data[:i] + bytes([data[i] ^ 1]) + data[i + 1:]

    def other_encoding(s):
        # Set a spare bit in the last digit without changing the decoded bytes.
        letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
        digits = s.rstrip("=")
        return digits[:-1] + letters[letters.index(digits[-1]) + 1] + s[len(digits):]

    a, b = ids["A"], ids["B"]
    x, y = b64(ml["A"]), b64(ml["B"])
    first, second = f"current {a} {x}\n", f"spare {b} {y}\n"
    files = []

    def key_file(name, text, keys=""):
        files.append(dict(name=name, data=b64(text.encode()), keys=keys))

    key_file("two pairs", first + second, "AB")
    key_file("in reverse order", second + first, "BA")
    key_file("comments and Windows lines", "# test\r\n\r\n" + first.rstrip() + " # first\r\n  " + second.rstrip(), "AB")
    key_file("empty", "")
    key_file("one pair", first)
    key_file("three pairs", first + second + f"later {ids['C']} {b64(ml['C'])}\n")
    key_file("two fields", f"current {a}\nspare {b}\n")
    key_file("only the first converted", first + f"spare {b}\n")
    key_file("only the second converted", f"current {a}\n" + second)
    key_file("four fields", first + second.rstrip() + " extra\n")
    key_file("same name", first + second.replace("spare ", "current "))
    key_file("same Ed25519", first + f"spare {a} {y}\n")
    key_file("same ML-DSA", first + f"spare {b} {x}\n")
    key_file("short Ed25519", first + f"spare {b64(bytes(31))} {y}\n")
    key_file("weak Ed25519", first + f"spare {b64(bytes(32))} {y}\n")
    key_file("short ML-DSA", first + f"spare {b} {b64(ml['B'][:-1])}\n")
    key_file("long ML-DSA", first + f"spare {b} {b64(ml['B'] + bytes(1))}\n")
    key_file("noncanonical Ed25519", first + f"spare {other_encoding(b)} {y}\n")
    key_file("noncanonical ML-DSA", first + f"spare {b} {other_encoding(y)}\n")
    key_file("swapped fields", first + f"spare {y} {b}\n")
    key_file("non-ASCII comment", first + second + "# é\n")

    def proof(by, context=PAIR_CONTEXT):
        return ids[by] + " " + b64(test_signature(by, base64.b64decode(ids[by]), context)) + "\n"

    pa, pb = proof("A"), proof("B")
    proofs = [dict(name=name, data=b64(text.encode()), keys="AB", good=good) for name, text, good in (
        ("in order", pa + pb, True), ("empty", "", False), ("missing", pa, False), ("repeated", pa + pa, False),
        ("extra", pa + pb + proof("C"), False), ("reversed", pb + pa, False), ("other partner", pa + proof("B2"), False),
        ("list context", pa + proof("B", LIST_CONTEXT), False), ("extra space", pa + pb.replace(" ", "  "), False))]

    payload = encoded()
    old, spare = inner("A", payload), inner("B", payload)
    good, backup = outer("A", old), outer("B", spare)
    header = good[:ML_LINE]
    prefix = LIST_CONTEXT + b" "
    digits = header[len(prefix):-1]
    sig = base64.b64decode(digits)
    broken = inner("B", b"not JSON\n")
    limit = payload.ljust(MAX_LIST - (len(old) - len(payload)), b" ")
    cases = []

    def case(name, data, result, signer=None, running="1.1.1"):
        cases.append(dict(name=name, keys="AB", data=b64(data), running=running, now=now, result=result, signer=signer))

    case("current key", good, "newer", "A")
    case("spare key", backup, "newer", "B")
    case("exactly 64 KiB inside", outer("A", inner("A", limit)), "newer", "A")
    case("nothing newer", good, "current", "A", "1.2.0")
    case("old file alone", old, "format")
    case("empty", b"", "format")
    case("first line alone", header, "format")
    for name, chars in (("4411 characters", digits[:-1]), ("4413 characters", digits + b"A"), ("padding", digits[:-1] + b"="),
                        ("URL alphabet", base64.urlsafe_b64encode(sig)), ("two spaces", b" " + digits), ("CR LF", digits + b"\r")):
        case(name, prefix + chars + b"\n" + old, "format")
    case("other label", header.replace(b"v1", b"v2") + old, "format")
    case("first line twice", header + good, "format")
    long_inner = sign_long(limit + b" ", ed["A"])
    case("64 KiB plus one inside", prefix + base64.b64encode(test_signature("A", long_inner, LIST_CONTEXT)) + b"\n" + long_inner, "format")
    case("inner CR LF", outer("A", old.replace(b"\n", b"\r\n", 1)), "format")
    case("inner two spaces", outer("A", old.replace(b" ", b"  ", 1)), "format")
    ed_line, _, rest = old.partition(b"\n")
    case("inner noncanonical base64", outer("A", other_encoding(ed_line.decode()).encode() + b"\n" + rest), "format")
    case("both right over broken JSON", outer("B", broken), "format")
    for where, i in (("start", 0), ("middle", len(sig) // 2), ("end", len(sig) - 1)):
        case("one bit at the " + where, wrap_paired(old, flip(sig, i)), "signature")
    case("other partner", outer("A", spare), "signature")
    case("B with B2's partner", outer("B2", spare), "signature")
    case("unknown key", outer("C", inner("C", payload)), "signature")
    case("proof context", outer("A", old, PAIR_CONTEXT), "signature")
    case("no context", outer("A", old, b""), "signature")
    case("without Ed25519 line", outer("A", old, over=payload), "signature")
    case("one byte more", good + b" ", "signature")
    case("first line of another release", header + inner("A", encoded("1.2.1")), "signature")
    case("right ML-DSA over wrong Ed25519", outer("A", wrap(payload, flip(ed["A"].sign(message(payload)), 0))), "signature")
    case("wrong ML-DSA over broken JSON", outer("A", broken), "signature")

    # Keep each old history's exact inner bytes, clock and expected state. Translate roles to permanent IDs.
    paired = []
    roles = {"current": "A", "spare": "B"}
    for h in histories:
        steps = []
        for original in h["steps"]:
            raw = base64.b64decode(original["data"])
            by = roles[open_list(raw, verify_ed)["key"]]
            steps.append({**original, "keys": "AB", "data": b64(outer(by, raw)),
                          "withdrawn": sorted(ids[roles[k]] for k in original["withdrawn"]),
                          "seen": {ids[roles[k]]: value for k, value in original["seen"].items()}})
        paired.append(dict(name=h["name"], steps=steps))

    def step(keys, data, running, result, seen, withdrawn="", when=now):
        return dict(keys=keys, data=b64(data), running=running, now=when, result=result,
                    seen={ids[k]: dict(version=v, number=n) for k, (v, n) in seen.items()}, withdrawn=sorted(ids[k] for k in withdrawn))

    def history(name, *steps):
        paired.append(dict(name=name, steps=steps))

    seen_a = {"A": ("1.2.0", now)}
    history("a bad spare list changes nothing",
            step("AB", good, "1.1.1", "newer", seen_a),
            step("AB", spare, "1.1.1", "format", seen_a),
            step("AB", outer("A", spare), "1.1.1", "signature", seen_a),
            step("AB", outer("B", inner("D", payload)), "1.1.1", "signature", seen_a),
            step("AB", outer("B", broken), "1.1.1", "format", seen_a),
            step("AB", backup, "1.1.1", "future", seen_a, when=now - MAX_AHEAD - 1),
            step("AB", good, "1.2.0", "current", seen_a))
    b3 = outer("B", inner("B", encoded("1.3.0", now + 1)))
    late = now + 3 * MAX_AGE
    c4 = outer("C", inner("C", encoded("1.4.0", late)))
    seen_b, seen_c = {"B": ("1.3.0", now + 1)}, {"C": ("1.4.0", late)}
    history("B moves up and keeps its history",
            step("AB", b3, "1.2.0", "newer", seen_b, "A"),
            step("BC", backup, "1.1.1", "old", seen_b, "A"),
            step("BC", b3, "1.3.0", "current", seen_b, "A"),
            step("AB", good, "1.1.1", "signature", seen_b, "A"))
    history("two key changes skipped",
            step("AB", c4, "1.2.0", "signature", {}, when=late),
            step("AB", b3, "1.2.0", "newer", seen_b, "A", late),
            step("BC", c4, "1.3.0", "newer", seen_c, "AB", late),
            step("CD", c4, "1.4.0", "current", seen_c, "AB", late))
    history("B is unknown to AC", step("AC", backup, "1.1.1", "signature", {}))

    return dict(contexts=dict(list=LIST_CONTEXT.decode(), proof=PAIR_CONTEXT.decode()), signers=signers,
                key_files=files, proofs=proofs, cases=cases, histories=paired)


def key_files(a, b, c):
    """(name, file): how a key file can look. `a`, `b`, `c`: three keys in base64. No keys: not one of it counts."""
    two = f"current {a}\nspare {b}\n"
    third = f"late {c}\n"
    enc = lambda s: s.encode()
    yield "two keys", enc(two)
    yield "the other way round", enc(f"spare {b}\ncurrent {a}\n")
    yield "comments and empty lines", enc(f"# The keys\n\n  # more\n{two}   \n")
    yield "a comment after a key", enc(f"current {a} # in use\nspare {b}#offline\n")
    yield "line ends from Windows", enc("# The keys\n" + two).replace(b"\n", b"\r\n")
    yield "no line end at the end", enc(two[:-1])
    yield "more spaces", enc(f"  current   {a}  \nspare  {b}\n")
    yield "three keys", enc(two + third)
    yield "one key", enc(f"current {a}\n")
    yield "nothing", b""
    yield "only comments", b"# The keys\n"
    for name, end in (("the line separator U+2028", "\u2028"), ("the paragraph separator U+2029", "\u2029"), ("U+0085", "\u0085"), ("a vertical tab", "\v"), ("a form feed", "\f"),
                      ("a carriage return alone", "\r"), ("a file separator", "\x1c")):
        yield f"{name} in a comment, and a key after it", enc(f"{two}# note{end}{third}")
    yield "a carriage return at the end", enc(two[:-1] + "\r")
    yield "two carriage returns", enc(two.replace("\n", "\r\r\n"))
    yield "a tab", enc(two.replace(" ", "\t"))
    yield "a space that doesn't break", enc(two.replace(" ", "\u00a0"))
    yield "a comment that isn't ASCII", enc(f"# The k\u00e9ys\n{two}")
    yield "a mark at the start", b"\xef\xbb\xbf" + enc(two)
    yield "not UTF-8", b"# \xff\n" + enc(two)
    yield "a zero in a comment", enc(f"{two}# \0\n")
    yield "a delete in a comment", enc(f"{two}# \x7f\n")
    yield "the same key twice", enc(f"current {a}\nspare {a}\n")
    yield "the same name twice", enc(f"current {a}\ncurrent {b}\n")
    yield "a key without a name", enc(f"current {a}\n{b}\n")
    yield "a word too many", enc(f"current {a}\nspare {b} old\n")
    yield "rubbish after the keys", enc(two + "third rubbish\n")
    yield "a key that is too short", enc(f"current {a}\nspare {base64.b64encode(bytes(range(31))).decode()}\n")
    yield "a key without its padding", enc(f"current {a}\nspare {b[:-1]}\n")
    # 32 bytes leave two bits of the last letter over, which must be zero.
    letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/"
    yield "a key that is written in another way", enc(f"current {a}\nspare {b[:-2]}{letters[letters.index(b[-2]) + 1]}=\n")
    for y in sorted(WEAK):
        for top in (0, 1 << 255):
            yield f"a weak key ({y % 1000}{', negative' if top else ''})", enc(f"current {a}\nspare {base64.b64encode((y | top).to_bytes(32, 'little')).decode()}\n")


# 150000 zeros, packed. As bytes, because not every zlib makes the same ones.
ZEROS = "edc13101000000c2a0f54f6d0b2fa0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000007818"


def mac_zips():
    """(name, zip): one as macOS makes it, and what must not be unpacked."""
    A = "Glide.app/"
    app = [(A, None), (A + "Contents/", None), (A + "Contents/MacOS/", None), (A + "Contents/MacOS/glide-viewer", "Glide"), (A + "Contents/MacOS/Glide", b"program" * 9), (A + "Contents/MacOS/glide-host", "Glide"),
           (A + "Contents/Info.plist", b"<plist/>")]

    def build(entries, change=lambda i, e: None, gap=b"", tail=b"", comment=b""):
        out, table = b"", b""
        for i, (name, content) in enumerate(entries):
            link, folder = isinstance(content, str), content is None
            data = content.encode() if link else content or b""
            e = {"name": name.encode() if isinstance(name, str) else name, "mode": 0o040755 if folder else 0o120755 if link else 0o100644, "extra": b"" if link else b"UX\x08\0" + b"\1" * 8,
                 "flags": 0 if link or folder else 8, "method": 0 if link or folder else 8, "made": 0x0315, "offset": None, "size": len(data), "crc": zlib.crc32(data)}
            e["local"] = e["name"]
            change(i, e)
            if "raw" in e:
                data = e["raw"]
            elif e["method"]:
                data = struct.pack("<BHH", 1, len(data), 0xffff ^ len(data)) + data  # the same with every zlib
            sizes = (e["crc"], len(data), e["size"])
            offset = len(out)
            out += struct.pack("<4s5H3I2H", b"PK\3\4", 20, e["flags"], e["method"], 0, 0, *((0, 0, 0) if e["flags"] & 8 else sizes), len(e["local"]), len(e["extra"])) + e["local"] + e["extra"] + data
            if e["flags"] & 8:
                out += struct.pack("<4s3I", b"PK\7\x08", *sizes)
            out += gap
            table += struct.pack("<4s6H3I5H2I", b"PK\1\2", e["made"], 20, e["flags"], e["method"], 0, 0, *sizes, len(e["name"]), len(e["extra"]), 0, 0, 0, e["mode"] << 16, offset if e["offset"] is None else e["offset"]) + e["name"] + e["extra"]
        return out + tail + table + struct.pack("<4s4H2IH", b"PK\5\6", 0, 0, len(entries), len(entries), len(table), len(out + tail), len(comment)) + comment

    def on(n, **what):
        return lambda i, e: e.update(what) if i == n else None
    good = build(app)
    yield "as macOS makes it", good
    yield "one file that isn't packed", build(app, on(6, method=0, flags=0))
    yield "really packed", build(app[:6] + [(app[6][0], bytes(150000))], on(6, raw=bytes.fromhex(ZEROS)))
    more = lambda *e: build(app + list(e))
    yield "one more file", more((A + "Contents/_CodeSignature/", None), (A + "Contents/_CodeSignature/CodeResources", b"x"))
    yield "a way up", more((A + "../evil", b"x"))
    yield "a way up in the middle", more((A + "Contents/../../../evil", b"x"))
    yield "from the root", more(("/tmp/evil", b"x"))
    yield "next to the app", more(("evil", b"x"))
    yield "another app", more(("Evil.app/", None), ("Evil.app/x", b"x"))
    yield "a name that only begins like it", more(("Glide.app.evil", b"x"))
    yield "an empty part", more((A + "Contents//evil", b"x"))
    yield "a dot as a part", more((A + "./evil", b"x"))
    yield "a backslash", more((A + "Contents\\evil", b"x"))
    yield "a colon", more((A + "Contents/a:b", b"x"))
    yield "a name with a zero", more((A + "Contents/a\0b", b"x"))
    yield "a name that isn't ASCII", more((A + "Contents/\u00e9", b"x"))
    yield "what goes with another file", more((A + "Contents/._Info.plist", b"x"))
    yield "another link", more((A + "Contents/evil", "/tmp"))
    yield "a link and something behind it", more((A + "Contents/evil", "/tmp"), (A + "Contents/evil/x", b"x"))
    yield "Glide's link to somewhere else", build([(n, "../../.." if n.endswith("glide-host") else c) for n, c in app])
    yield "something behind Glide's link", more((A + "Contents/MacOS/glide-host/x", b"x"))
    yield "something behind a file", more((A + "Contents/Info.plist/x", b"x"))
    yield "a file twice", more((A + "Contents/Info.plist", b"x"))
    yield "a file twice, in capitals", more((A + "Contents/INFO.plist", b"x"))
    yield "a file without its folder", more((A + "Contents/Resources/x", b"x"))
    yield "a folder that is a file", build(app, on(1, mode=0o100755))
    yield "a device", build(app, on(6, mode=0o020644))
    yield "with another user's rights", build(app, on(4, mode=0o104755))
    yield "made on another system", build(app, on(6, made=0x0014))
    yield "two names for one file", build(app, on(6, local=b"Glide.app/../../evil "[:19] + b"xx"))
    yield "two names of the same length", build(app, on(6, local=b"Glide.app/../../../evil.pl"))
    yield "another name hidden in it", build(app, on(6, extra=b"up\x06\0\1....x"))
    yield "with a password", build(app, on(6, flags=9))
    yield "packed in another way", build(app, on(6, method=0, flags=0, size=99))
    # The whole entry of a file next to the app, as it would stand in the zip, inside of another one.
    evil = more(("../evil", b"evil"))
    evil = evil[int.from_bytes(good[-6:-2], "little"):evil.index(b"PK\1\2")]
    plist = b"<plist/>"
    stored = struct.pack("<BHH", 1, len(plist), 0xffff ^ len(plist)) + plist
    after = lambda n: struct.pack("<4s3I", b"PK\7\x08", zlib.crc32(plist), n, len(plist))
    yield "an entry hidden in a packed one", build(app, on(6, raw=stored + after(len(stored)) + evil))
    inside = plist + after(len(plist)) + evil
    yield "an entry hidden in one that isn't packed", build(app, on(6, method=0, raw=inside, size=len(inside), crc=zlib.crc32(inside)))
    yield "not packed, and its size comes after it", build(app, on(6, method=0))
    yield "packed data that goes on", build(app, on(6, raw=b"\0" + stored[1:]))
    yield "packed data that ends early", build(app, on(6, raw=stored + b"x"))
    yield "packed data that is none", build(app, on(6, raw=b"\xff" * 13))
    yield "nothing where there is something", build(app, on(6, raw=b""))
    yield "longer than it says", build(app, on(6, size=7))
    yield "shorter than it says", build(app, on(6, size=9))
    yield "another checksum", build(app, on(6, crc=1))
    yield "another checksum, not packed", build(app, on(6, method=0, flags=0, crc=1))
    yield "more than an app can be", build(app, on(6, size=1 << 30))
    yield "a wrong place in the table", build(app, on(6, offset=0))
    yield "something between the files", build(app, gap=b"x")
    yield "something before the table", build(app, tail=b"PK\3\4 hidden")
    yield "something after the end", good + b"x"
    yield "a comment", build(app, comment=b"hello")
    yield "cut off", good[:-1]
    yield "nothing in it", struct.pack("<4s4H2IH", b"PK\5\6", 0, 0, 0, 0, 0, 0, 0)
    yield "empty", b""


def sign_long(p, k):
    return MAGIC.encode() + b" " + base64.b64encode(k.sign(message(p))) + b"\n" + p


def crypto_verify(key, sig, msg, context=None):
    from cryptography.exceptions import InvalidSignature
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PublicKey
    from cryptography.hazmat.primitives.asymmetric.mldsa import MLDSA65PublicKey
    try:
        if context is None:
            Ed25519PublicKey.from_public_bytes(key).verify(sig, msg)
        else:
            MLDSA65PublicKey.from_public_bytes(key).verify(sig, msg, context)
        return True
    except InvalidSignature:
        return False


def selftest_paired(program, v):
    assert v["contexts"] == {"list": "glide-update-mldsa65-v1", "proof": "glide-update-pair-v1"}
    signers = v["signers"]
    assert signers["B"]["ed25519"] == signers["B2"]["ed25519"] and signers["B"]["mldsa65"] != signers["B2"]["mldsa65"]
    raw = base64.b64decode

    def pairs(keys):
        return [(n, raw(signers[n]["ed25519"]), raw(signers[n]["mldsa65"])) for n in keys]

    for group in ("cases", "key_files", "proofs", "histories"):
        assert len({c["name"] for c in v[group]}) == len(v[group]), group
    assert {c["name"]: c["keys"] for c in v["key_files"] if c["keys"]} == {
        "two pairs": "AB", "in reverse order": "BA", "comments and Windows lines": "AB"}
    for c in v["key_files"]:
        found = read_pairs(raw(c["data"]))
        assert [p[1:] for p in found] == [p[1:] for p in pairs(c["keys"])], c["name"]
        if found:
            try:
                read_keys(raw(c["data"]))
                raise AssertionError("the old reader took three fields")
            except SystemExit:
                pass
    assert [p["name"] for p in v["proofs"] if p["good"]] == ["in order"]
    assert {c["name"]: c["result"] for c in v["cases"] if c["signer"]} == {
        "current key": "newer", "spare key": "newer", "exactly 64 KiB inside": "newer", "nothing newer": "current"}
    cases = {c["name"]: c for c in v["cases"]}
    assert len(raw(cases["exactly 64 KiB inside"]["data"])) == 69973
    assert len(raw(cases["64 KiB plus one inside"]["data"])) == 69974
    assert {n for n, c in cases.items() if c["result"] == "format"} == {
        "old file alone", "empty", "first line alone", "4411 characters", "4413 characters", "padding", "URL alphabet",
        "two spaces", "CR LF", "other label", "first line twice", "64 KiB plus one inside", "inner CR LF",
        "inner two spaces", "inner noncanonical base64", "both right over broken JSON"}
    assert {n for n, c in cases.items() if c["result"] == "signature"} == {
        "one bit at the start", "one bit at the middle", "one bit at the end", "other partner", "B with B2's partner",
        "unknown key", "proof context", "no context", "without Ed25519 line", "one byte more", "first line of another release",
        "right ML-DSA over wrong Ed25519", "wrong ML-DSA over broken JSON"}
    assert [[s["result"] for s in h["steps"]] for h in v["histories"]] == [
        ["newer", "old", "newer", "signature", "newer"], ["future", "newer"], ["future", "newer"],
        ["current", "old", "signature"], ["newer", "old", "old"], ["newer", "newer"],
        ["newer", "format", "signature", "signature", "format", "future", "current"],
        ["newer", "old", "current", "signature"], ["signature", "newer", "newer", "current"], ["signature"]]

    for verify in (paired_verify(program), crypto_verify):
        for p in v["proofs"]:
            assert check_proofs(raw(p["data"]), pairs(p["keys"]), verify) == p["good"], p["name"]
        for c in v["cases"]:
            signer = None
            try:
                found = open_paired(raw(c["data"]), pairs(c["keys"]), verify)
                signer = found["key"]
                result = decide(found, c["running"], 0, "", c["now"])
            except Refused as e:
                result = str(e)
            assert result == c["result"], (c["name"], result)
            assert signer == (signers[c["signer"]]["ed25519"] if c["signer"] else None), c["name"]
        for h in v["histories"]:
            memory = Memory([])
            for i, step in enumerate(h["steps"]):
                try:
                    result = memory.look_paired(raw(step["data"]), pairs(step["keys"]), verify, step["running"], step["now"])
                except Refused as e:
                    result = str(e)
                assert result == step["result"], (h["name"], i, result)
                assert sorted(memory.withdrawn) == step["withdrawn"], (h["name"], i)
                assert {k: dict(number=n, version=s) for k, (n, s) in memory.seen.items()} == step["seen"], (h["name"], i)
    print(f"paired: {len(cases)} cases, {len(v['histories'])} histories, {len(v['key_files'])} key files and "
          f"{len(v['proofs'])} proofs with OpenSSL and cryptography: OK")


def selftest():
    program = paired_openssl()
    v = vectors(program)
    selftest_paired(program, v["paired"])
    with tempfile.TemporaryDirectory() as root:
        selftest_new_keys(program, root)
    want = {"a newer version": "newer", "signed with the spare key": "newer", "signed with another key": "signature", "the running version": "current",
            "a list behind the last one": "old", "nothing newer in an older list": "old", "something newer in an older list": "newer",
            "one byte changed": "signature", "signed without the first line": "signature", "another version's file": "format", "too long": "format",
            "a system from later": "newer", "a Mac download for Apple silicon alone": "newer", "both downloads for Macs": "newer",
            "the other Mac download's name": "format", "no Glide.exe": "format", "signed two days from now": "newer", "signed later than that": "future"}
    got = {c["name"]: c["result"] for c in v["cases"]}
    assert len(got) == len(v["cases"]), "a name twice"
    for k, r in want.items():
        assert got[k] == r, (k, got[k])
    steps = {h["name"]: [s["result"] for s in h["steps"]] for h in v["histories"]}
    assert steps["a mistake is signed, and the spare key puts it right"] == ["newer", "old", "newer", "signature", "newer"], steps
    assert steps["an old list of the spare key withdraws the other one too"] == ["current", "old", "signature"], steps
    assert steps["the key in use doesn't withdraw the spare"] == ["newer", "newer"], steps
    assert [z["name"] for z in v["mac_zips"] if z["good"]] == ["as macOS makes it", "one file that isn't packed", "really packed", "one more file"]
    assert len({f["name"] for f in v["key_files"]}) == len(v["key_files"]), "a name twice"
    assert {f["name"]: len(f["keys"]) for f in v["key_files"] if f["keys"]} == {
        "two keys": 2, "the other way round": 2, "comments and empty lines": 2, "a comment after a key": 2, "line ends from Windows": 2,
        "no line end at the end": 2, "more spaces": 2, "three keys": 3, "one key": 1}
    for not_a_point in (bytes([2]) + bytes(31), bytes([7]) + bytes(31), b"", bytes(31)):
        assert not is_key(not_a_point)
    for bad in v["not_versions"]:
        assert version_key(bad) is None, bad
    for name, b in MESSAGES:
        if name != "UpdateHost":
            kind, f = decode_message(b)
            assert {"app": host_app, "state": update_state}[kind](*f) == b, name
            for n in range(1, len(b)):
                try:
                    decode_message(b[:n])
                    raise AssertionError(f"{name} cut at {n} was read")
                except ValueError:
                    pass
    log = ("# Changelog\n\n## [Unreleased]\n\n- Not this.\n\n## [1.2.0] - 2027-01-15\n\n### Added\n\n- **Updates.** Glide says so.\n"
           "  More [here](docs/X.md).\n- Sound from `glide host` works with 1.5 channels (#12). Really.\n\n### Fixed\n\n- A bug\n  on two lines\n\n## [1.1.0] - 2026\n\n- Old.\n")
    notes = changelog_notes(log, "1.2.0")
    assert notes == [{"kind": "new", "text": "Updates."}, {"kind": "new", "text": "Sound from glide host works with 1.5 channels."},
                     {"kind": "fixed", "text": "A bug on two lines"}], notes
    assert changelog_notes(log.replace("### Added", "### In short\n\n- Short.\n\n### Added"), "1.2.0") == [{"kind": "changed", "text": "Short."}]
    # The whole way a release goes, with openssl as the signer.
    with tempfile.TemporaryDirectory() as d:
        p = lambda n: os.path.join(d, n)
        with open(p("Glide-1.2.0-macos-universal.zip"), "wb") as f:
            f.write(next(mac_zips())[1])
        with zipfile.ZipFile(p("Glide-1.2.0-windows-x64.zip"), "w") as z:
            z.writestr("Glide.exe", "MZ")
            z.writestr("LICENSE.txt", "MIT")
        raws = []
        for n in ("a", "b"):
            subprocess.run([openssl(), "genpkey", "-algorithm", "ed25519", "-out", p(n)], check=True, capture_output=True)
            der = subprocess.run([openssl(), "pkey", "-in", p(n), "-pubout", "-outform", "DER"], check=True, capture_output=True).stdout
            assert der.startswith(SPKI)
            raws.append((n, der[len(SPKI):]))
        payload = make(d, log, "1.2.0", int(time.time()), "2027-01-15")
        for n in ("a", "b"):
            with open(p("list"), "wb") as f:
                f.write(wrap(payload, openssl_sign(p(n), message(payload))))
            first = [k for k in raws if k[0] == n] + [k for k in raws if k[0] != n]
            assert check(d, first, "1.2.0", p("list"))["key"] == n
            try:
                check(d, first[::-1], "1.2.0", p("list"))
                raise AssertionError("signed with the second key")
            except SystemExit as e:
                assert "the first key" in str(e) and "Don't reorder" in str(e), e
        selftest_release(d, raws, log)
        for n in ("a", "b"):
            with open(p("list"), "wb") as f:
                f.write(wrap(payload, openssl_sign(p(n), message(payload))))
            for keys in ([], [k for k in raws if k[0] != n]):
                try:
                    check(d, keys, "1.2.0", p("list"))
                    raise AssertionError("another key's signature was taken")
                except Refused as e:
                    assert str(e) == "signature"
        with open(p("Glide-1.2.0-windows-x64.zip"), "ab") as f:
            f.write(b"x")
        try:
            check(d, raws, "1.2.0", p("list"))
            raise AssertionError("a changed file was taken")
        except SystemExit:
            pass
    print(f"glide_update: {len(v['cases'])} cases, {len(v['histories'])} histories, {len(v['mac_zips'])} zips and a signed release: OK")


def selftest_release(d, raws, log):
    """`release` against a GitHub that is a few answers."""
    import io, shutil
    from unittest import mock
    sha = "ab" * 20
    good = {"sha": sha, "status": "behind", "VERSION": "1.2.0\n", "newest": "v1.1.0", "draft": True, "CHANGELOG.md": log,
            KEYS: key_lines(raws).replace("  ", "")}
    public = os.path.join(d, "public.txt")
    uploaded = []

    def go(key="a", typed="1.2.0", tag="v1.2.0", commit=None, own=good[KEYS], vault=None, **other):
        """`own`: public.txt next to the key. None: there is none. `vault`: 1Password instead of both."""
        said = {**good, **other}
        said[KEYS] = said[KEYS] if isinstance(said[KEYS], bytes) else said[KEYS].encode()
        uploaded.clear()
        if own is None:
            os.unlink(public)
        else:
            with open(public, "wb") as f:
                f.write(own if isinstance(own, bytes) else own.encode())
        tags = iter([said["sha"]])  # asked once: later it may be another commit

        def ask(*a):
            if a[0] == "api":
                path = a[1].removeprefix(f"repos/{REPO}/")
                if path == f"commits/refs/tags/{tag}":
                    return next(tags).encode()
                if path.startswith("contents/"):
                    name, _, ref = path.removeprefix("contents/").partition("?ref=")
                    assert ref == sha
                    return said[name] if name == KEYS else said[name].encode()
                return {f"compare/main...{sha}": said["status"], f"commits/{sha}": "2027-01-15  Release"}[path].encode()
            if a[:2] == ("release", "view"):
                return json.dumps({"isDraft": said["draft"]} if a[2] == tag else {"tagName": said["newest"]}).encode()
            if a[:2] == ("release", "download"):
                shutil.copy(os.path.join(d, a[a.index("--pattern") + 1]), a[a.index("--dir") + 1])
            elif a[:2] == ("attestation", "verify"):
                need = {"--source-digest": sha, "--source-ref": f"refs/tags/{tag}", "--repo": REPO, "--signer-workflow": f"{REPO}/.github/workflows/release.yml"}
                assert all(a[a.index(k) + 1] == x for k, x in need.items()) and "--deny-self-hosted-runners" in a, a
                if said.get("attested") is False:
                    raise SystemExit("error: gh attestation verify failed")
            else:
                assert a[:3] == ("release", "upload", tag), a
                with open(a[3], "rb") as f:
                    uploaded.append(f.read())
            return b""
        # The keys at the tag stand for the two of 1.1.1. That no others do is in test_glide_update.py.
        try:
            legacy = [(n, b64(k)) for n, k in read_keys(said[KEYS])]
        except SystemExit:
            legacy = []
        with contextlib.redirect_stdout(io.StringIO()), mock.patch.dict(globals(), {"LEGACY": tuple(legacy)}):
            if commit:
                fetch(tag, d, commit, ask=ask)
            else:
                release(tag, None if vault else os.path.join(d, key), ask=ask, confirm=lambda _: typed, vault=vault)
        return list(uploaded)
    assert open_list(go()[0], openssl_verify(raws))["key"] == "a"
    assert len(go(draft=False, newest="v1.2.0")) == 1, "a new date for the newest release"
    lines = good[KEYS].splitlines(True)
    swapped = lines[1] + lines[0]
    assert open_list(go("b", own=swapped, **{KEYS: swapped})[0], openssl_verify(raws))["key"] == "b", "a change of keys"
    # The same keys, written in another way.
    for text in (good[KEYS].replace("\n", "\r\n"), "# The keys\n\n" + lines[0].replace("\n", " # in use\n") + lines[1]):
        assert len(go(**{KEYS: text})) == 1 and len(go(own=text)) == 1, text
    third = f"late {base64.b64encode(bytes([0x58]) + b'f' * 31).decode()}\n"
    assert read_keys(third.encode()), "a key like any other"
    other_spare = lines[0] + third.replace("late", "spare")
    not_mine = {"swapped": swapped, "another spare": other_spare, "another first key": third.replace("late", "current") + lines[1], "one line more": good[KEYS] + third,
                "another name": good[KEYS].replace(lines[1][:2], "c "), "one key in a comment": lines[0] + "# " + lines[1],
                **{f"hidden behind {end!r}": f"{good[KEYS]}# note{end}{third}" for end in ("\u2028", "\u0085", "\v", "\r")}}
    for why, text in not_mine.items():
        for where in ({KEYS: text}, {"own": text}):
            try:
                go(**where)
                raise AssertionError(f"{why}: signed")
            except SystemExit:
                assert not uploaded, why
    for why, other in {"the spare by mistake": {"key": "b"}, "not on main": {"status": "diverged"}, "ahead of main": {"status": "ahead"}, "a moved tag": {"commit": "cd" * 20}, "an old draft": {"newest": "v1.2.0"},
                       "an older draft": {"newest": "v1.10.0"}, "not the newest": {"draft": False, "newest": "v1.3.0"}, "one key": {KEYS: lines[0]}, "one key everywhere": {KEYS: lines[0], "own": lines[0]}, "no public.txt": {"own": None}, "an empty public.txt": {"own": ""},
                       "another VERSION": {"VERSION": "1.2.1"}, "not confirmed": {"typed": "yes"}, "not attested": {"attested": False}, "a candidate": {"tag": "v1.2.0-rc.1"}}.items():
        try:
            go(**other)
            raise AssertionError(f"{why}: signed")
        except SystemExit:
            assert not uploaded, why

    # The same with the keys in 1Password. `seeds`: the private halves as openssl wrote them.
    seeds = []
    for n, _ in raws:
        der = subprocess.run([openssl(), "pkey", "-in", os.path.join(d, n), "-outform", "DER"], check=True, capture_output=True).stdout
        assert der.startswith(PKCS8) and len(der) == len(PKCS8) + 32
        seeds.append(der[len(PKCS8):])
    named = [("current", raws[0][1]), ("spare", raws[1][1])]
    apps = {KEYS: key_lines(named).replace("  ", "")}
    asked = []

    def onepassword(titles=("Glide update key", "Glide spare key"), order=(0, 1), private=None, kind="ssh-ed25519"):
        s = lambda *parts: b"".join(len(x).to_bytes(4, "big") + x for x in parts)

        def answer(*a):
            asked.append(a[-1])
            if a[:2] == ("item", "list"):
                return json.dumps([{"id": f"i{n}", "title": t, "vault": {"id": "v"}} for n, t in enumerate(titles)]).encode()
            assert a[0] == "read" and len(a) == 2, a
            n = int(a[1].removeprefix("op://v/i")[0])
            pub = raws[order[n]][1]
            if a[1].endswith("/public key"):
                return f"{kind} {base64.b64encode(s(b'ssh-ed25519', pub)).decode()}\n".encode()
            assert a[1] == f"op://v/i{n}/private key?ssh-format=openssh", a
            seed = seeds[order[n] if private is None else private]
            inner = b"1234" * 2 + s(b"ssh-ed25519", pub, seed + pub, b"") + bytes(range(1, 6))
            blob = base64.b64encode(b"openssh-key-v1\0" + s(b"none", b"none", b"") + b"\0\0\0\1" + s(s(b"ssh-ed25519", pub), inner)).decode()
            return "\n".join(["-----BEGIN OPENSSH PRIVATE KEY-----", *re.findall(".{1,70}", blob), "-----END OPENSSH PRIVATE KEY-----", ""]).encode()
        return answer
    assert open_list(go(vault=onepassword(), **apps)[0], openssl_verify(named))["key"] == "current"
    assert asked[-1] == "op://v/i0/private key?ssh-format=openssh" and not any("i1/private" in x for x in asked), asked
    for why, (other, vault) in {"no spare": ({}, {"titles": ("Glide update key",)}), "two of one name": ({}, {"titles": ("Glide update key", "Glide spare key", "Glide update key")}),
                                "the other way round": ({}, {"order": (1, 0)}), "another kind": ({}, {"kind": "ssh-rsa"}), "not confirmed": ({"typed": "yes"}, {}),
                                "other keys in the release": ({KEYS: good[KEYS]}, {}), "not attested": ({"attested": False}, {})}.items():
        asked.clear()
        try:
            go(vault=onepassword(**vault), **{**apps, **other})
            raise AssertionError(f"{why}: signed")
        except SystemExit:
            assert not uploaded and not any("/private key" in x for x in asked), why
    try:
        go(vault=onepassword(private=1), **apps)
        raise AssertionError("a private half of another key: signed")
    except SystemExit:
        assert not uploaded


def selftest_new_keys(program, root):
    """`continuity`, the record, and `new_keys` against a GitHub and a 1Password that are a few answers."""
    import contextlib, io, traceback
    from unittest import mock
    from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
    ed = {n: Ed25519PrivateKey.generate().public_key().public_bytes_raw() for n in "ABCD"}
    seeds = {n: os.urandom(32) for n in ("A", "B", "B2", "C", "D")}
    ml = {n: ml_public(program, x) for n, x in seeds.items()}
    digest = lambda key: hashlib.sha256(key).hexdigest()
    pair = lambda n: (b64(ed[n[0]]), digest(ml[n]))
    bare = [(b64(ed[n]), None) for n in "AB"]
    AB, BC, AC, CD = ([pair(n) for n in x] for x in ("AB", "BC", "AC", "CD"))

    for so_far, new, want in (
            ([bare], AB, "same"), ([bare], BC, "promoted"), ([bare], AC, "spare"), ([bare, AB], AB, "same"), ([bare, AB], BC, "promoted"),
            ([bare, AB], AC, "spare"), ([bare, AB, BC], CD, "promoted"), ([bare, AB], CD, "by hand"), ([bare, AB], AB[::-1], "refused"),
            ([bare, AB, BC], AB, "refused"), ([bare, AB, BC], [pair("C"), pair("A")], "refused"), ([bare, AB], [pair("B2"), pair("C")], "refused"),
            ([bare, AB], [pair("A"), pair("B2")], "refused"), ([bare, AB], [(b64(ed["D"]), digest(ml["A"])), pair("C")], "refused"), ([bare, AB], bare, "refused"),
            ([bare, AB, bare], [pair("B2"), pair("C")], "refused"), ([bare, AB], AB[:1], "refused"), ([bare, AB], [pair("A"), pair("A")], "refused"),
            # More than in the design.
            ([bare], CD, "by hand"), ([bare], AB[::-1], "refused"), ([bare], [pair("C"), pair("B")], "refused"), ([bare, AB, BC], BC, "same"),
            ([bare, AB, BC], [pair("B"), pair("D")], "spare"), ([bare, AB, BC], [pair("B"), pair("A")], "refused"), ([bare, AB, AC], [pair("C"), pair("B")], "refused"),
            ([bare, AB, AC], CD, "promoted"), ([bare, AB, BC], [pair("D"), pair("A")], "refused"), ([bare, AB], [pair("A"), (b64(ed["C"]), digest(ml["B"]))], "refused"),
            ([bare, AB], [pair("A"), (b64(ed["C"]), digest(ml["A"]))], "refused"), ([bare, AB], [pair("A"), (b64(ed["B"]), None)], "refused"), ([bare, AB], AB + [pair("C")], "refused"),
            ([bare, AB, BC, CD], [pair("D"), pair("A")], "refused"), ([bare], [(b64(ed["A"]), digest(ml["B"])), (b64(ed["B"]), digest(ml["A"]))], "same")):
        assert continuity(so_far, new).split(":")[0] == want, (want, continuity(so_far, new))

    texts = lambda *names: "".join(f"{role} {b64(ed[n[0]])} {b64(ml[n])}\n" for role, n in zip(("current", "spare"), names)).encode()
    bare_file = "".join(f"{role} {e}\n" for role, (e, _) in zip(("current", "spare"), bare)).encode()
    record = lambda *sets: "# A comment\n" + "".join(record_line(i, v, k) for i, (v, k) in enumerate(sets, 1))
    first, second, third = ("1.0.0", bare), ("1.2.0", AB), ("1.3.0", BC)
    legacy = tuple((role, e) for role, (e, _) in zip(("current", "spare"), bare))
    here = mock.patch.dict(globals(), {"LEGACY": legacy})
    tried = mock.patch.dict(globals(), {"paired_openssl": lambda: program})  # not again for each of the runs below

    def refuses(f, *a, **more):
        try:
            f(*a, **more)
        except SystemExit as e:
            return str(e)
        raise AssertionError("it went through")

    with here:
        assert key_set(bare_file, "") == bare and key_set(texts("A", "B"), "") == AB
        for other in (b"", bare_file[::-1], bare_file.replace(b"spare", b"other"), b"".join(bare_file.splitlines(True)[::-1]), texts("A"), texts("A", "A"),
                      bare_file.splitlines(True)[0] + texts("A", "B").splitlines(True)[1], bare_file + texts("C")):
            refuses(key_set, other, "")
        assert read_record(record(first, second, third).encode()) == [first, second, third]
        full = record(first, second, third)
        for why, text in {"nothing": "", "no first line": record(second), "wrong first version": record(("1.0.1", bare)), "another first set": record(("1.0.0", [bare[1], bare[0]])), "a line twice": record(first, second, ("1.3.0", AB)),
                          "older": record(first, ("1.0.0", AB)), "no pairs later": record(first, second, ("1.3.0", bare)), "a new partner": record(first, second, ("1.3.0", [pair("B2"), pair("C")])),
                          "another name": full.replace("glide-update-3", "glide-update-4"), "a field too many": full.rstrip("\n") + " x\n", "one field less": full.rsplit(" ", 1)[0], "in capitals": full.replace(AB[0][1], AB[0][1].upper()),
                          "no key": full.replace(bare[1][0], b64(bytes(32))), "one half": record(first, ("1.2.0", [AB[0], bare[1]])), "not ASCII": full.replace("A comment", "\u00e9"),
                          "no version": full.replace("1.3.0", "1.3")}.items():
            assert refuses(read_record, text.encode()), why

    # The commands themselves, each with an `op` that notes its limits for core dumps and fails. The shell before it allows
    # as much as it can, or a limit that is 0 anyway would hide a missing call.
    with tempfile.TemporaryDirectory() as d:
        with open(os.path.join(d, "op"), "w") as f:
            f.write('#!/bin/sh\n(ulimit -Sc; ulimit -Hc) > "$0.limits"\nexit 1\n')
        os.chmod(f.name, 0o755)
        for more in ([], ["--rehearse"]):
            r = subprocess.run(["sh", "-c", 'ulimit -Sc "$(ulimit -Hc)"; exec "$@"', "sh", sys.executable, "-IB", os.path.abspath(__file__), "new-keys", "--1password", *more],
                               env={**os.environ, "HOME": d, "PATH": d + os.pathsep + os.environ["PATH"]}, stdin=subprocess.DEVNULL, capture_output=True, text=True)
            assert r.returncode == 1 and "What it says isn't shown" in r.stderr, r.stderr
            with open(f.name + ".limits") as limits:
                assert limits.read() == "0\n0\n", "a program that is started could leave a core dump"
            os.unlink(f.name + ".limits")
    with mock.patch.dict(sys.modules, {"resource": None}):
        assert "core dumps" in refuses(no_core_dumps)

    class Vault:
        """What `op` does, as its documentation says. It checks that nobody asks for too much, and errors repeat the input."""
        def __init__(self, own="AB", have=(), role=("Glide update key", "Glide spare key")):
            self.folder = tempfile.mkdtemp(dir=root)
            self.own, self.role, self.items, self.asked, self.before, self.hook, self.secrets = own, role, [], [], None, lambda what: None, set(seeds.values())
            for n in have:
                self.add(ed[n[0]], ml[n], seeds[n])

        def add(self, e, public, seed, **other):
            fields = [dict(label=x, type=t, value=b64(raw)) for x, t, raw in (("ed25519", "STRING", e), ("mldsa65", "STRING", public), ("seed", "CONCEALED", seed))]
            self.items.append({"id": f"m{len(self.items)}", "title": OnePassword.TITLE + b64(e)[:8], "vault": {"id": "v"}, "tags": [OnePassword.TAG], "category": "SECURE_NOTE",
                               "fields": fields, "archived": False, **other})

        def run(self, args, input):
            flag = lambda n: args[args.index(n) + 1] if n in args else None
            assert args[-1] == "--cache=false"
            if args[:2] == ["account", "list"]:
                return [{"url": "shared.example", "account_uuid": a, "user_uuid": "u" + a, "email": f"{a}@example.com"} for a in getattr(self, "accounts", ["acc"])]
            assert flag("--account") == "acc", args
            if args[:2] == ["account", "get"]:
                return {"name": "Mine"}
            if args[:2] == ["vault", "get"]:
                assert args[2] == "v"
                return {"name": "Private", "id": "v"}
            if args[0] == "read":
                n = int(args[1].removeprefix("op://v/i").removesuffix("/public key"))
                blob = b"".join(len(x).to_bytes(4, "big") + x for x in (b"ssh-ed25519", ed[self.own[n]]))
                return f"ssh-ed25519 {b64(blob)}\n"
            what = args[1]
            if what == "list" and flag("--categories") == "SSH Key":
                return [{"id": f"i{n}", "title": t, "vault": {"id": "v"}} for n, t in enumerate(self.role)]
            if what == "list":
                assert flag("--tags") or flag("--categories") == "Secure Note", args
                self.hook("list")
                return [{k: i[k] for k in ("id", "title", "vault", "tags", "category")} for i in self.items if (not i["archived"] or "--include-archive" in args)
                        and not i.get("hidden") and (flag("--tags") is None or any(t.split("/")[0] == flag("--tags") for t in i["tags"]))]
            if what == "create":
                assert args[2] == "-" and flag("--vault") == "v"
                new = json.loads(input)
                self.secrets.add(base64.b64decode(new["fields"][2]["value"]))
                self.hook("before")
                self.items.append({**new, "id": f"m{len(self.items)}", "vault": {"id": "v"}, "archived": False})
                self.hook("made")
                return self.items[-1]
            assert what == "get" and flag("--fields").startswith("label=") and "," not in flag("--fields"), f"a whole item: {args}"
            label = flag("--fields").removeprefix("label=")
            assert (label == "seed") == ("--reveal" in args)
            self.asked.append(label)
            self.hook(label)
            item = next(i for i in self.items if i["id"] == args[2] and i["vault"]["id"] == flag("--vault"))
            got = [f for f in item["fields"] if f["label"] == label]
            if not got:
                raise OSError("no such field")
            return got if len(got) > 1 else got[0]

        def __call__(self, cmd, **how):
            """In the place of subprocess.run: every program that is started passes here."""
            env = how.get("env") or {}
            shown = repr(cmd) + repr(env)
            assert not any(form in shown for x in self.secrets for form in (b64(x), x.hex(), repr(x)[2:-1])), "a seed in an argument or the environment"
            if cmd[0] != "op":
                return started(cmd, **how)
            assert how["capture_output"] and not any(k.startswith("OP_") and k != "OP_SESSION_x" for k in env)
            try:
                out = self.run(cmd[1:], how.get("input"))
                return subprocess.CompletedProcess(cmd, 0, (out if isinstance(out, str) else json.dumps(out)).encode(), b"")
            except OSError:
                return subprocess.CompletedProcess(cmd, 1, b"", b"error: " + b"".join(b64(x).encode() for x in self.secrets) + (how.get("input") or b""))

    started = subprocess.run
    sha, tip = "ab" * 20, "cd" * 20

    def github(**other):
        said = {"tag": "v1.1.1", "draft": False, "pre": False, "status": "behind", "keys": bare_file, "main": bare_file, "record": record(first), "attested": True, **other}
        said.setdefault("inside", said["keys"])

        def ask(*a):
            tag = said["tag"]
            if a[:2] == ("release", "view"):
                return json.dumps({"tagName": tag, "isDraft": said["draft"], "isPrerelease": said["pre"]}).encode()
            if a[:2] == ("release", "download"):
                assert a[2] == tag and a[a.index("--pattern") + 1] == f"Glide-{tag[1:]}-macos-universal.zip"
                with zipfile.ZipFile(os.path.join(a[a.index("--dir") + 1], a[a.index("--pattern") + 1]), "w") as z:
                    for name in ("", "Contents/", "Contents/Resources/", *(["Contents/Resources/update-keys.txt"] if said["inside"] is not None else [])):
                        i = zipfile.ZipInfo("Glide.app/" + name)
                        i.create_system, i.external_attr = 3, (0o100644 if name.endswith("txt") else 0o040755) << 16
                        z.writestr(i, said["inside"] if name.endswith("txt") else b"")
                return b""
            if a[:2] == ("attestation", "verify"):
                need = {"--source-digest": sha, "--source-ref": f"refs/tags/{tag}", "--repo": REPO, "--signer-workflow": f"{REPO}/.github/workflows/release.yml"}
                assert all(a[a.index(k) + 1] == x for k, x in need.items()) and "--deny-self-hosted-runners" in a
                if not said["attested"]:
                    raise SystemExit("error: gh attestation verify failed")
                return b""
            return {f"commits/refs/tags/{tag}": sha.encode(), f"compare/main...{sha}": said["status"].encode(), "commits/main": tip.encode(), f"contents/{KEYS}?ref={sha}": said["keys"],
                    f"contents/{RECORD}?ref={sha}": said.get("past", said["record"]).encode(), f"contents/VERSION?ref={tip}": said.get("next_version", tag[1:]).encode(),
                    f"contents/{KEYS}?ref={tip}": said["main"], f"contents/{RECORD}?ref={tip}": said["record"].encode()}[a[1].removeprefix(f"repos/{REPO}/")]
        return ask

    def go(vault, typed="yes", account=None, directory=None, store=OnePassword, **other):
        """(what it printed, the files or None, why it stopped). No seed may be in any of it."""
        said, result, why = io.StringIO(), None, ""
        vault.asked.clear()

        def confirm(question):
            vault.before = list(vault.asked)
            assert "seed" not in vault.before
            print(question)
            return typed

        def random(n):
            seed = os.urandom(n)
            vault.secrets.add(seed)
            return seed
        settings = {"OP_ACCOUNT": "other", "OP_DEBUG": "true", "OP_SERVICE_ACCOUNT_TOKEN": "x", "OP_INCLUDE_ARCHIVE": "true", "OP_SESSION_x": "y"}
        with here, tried, mock.patch.dict(globals(), FOLDER=vault.folder), mock.patch.object(subprocess, "run", vault), mock.patch.dict(os.environ, settings), contextlib.redirect_stdout(said), contextlib.redirect_stderr(said):
            try:
                place = store(account, wait=lambda _: vault.hook("wait"))
                result = rehearse(place, confirm) if store is Rehearsal else new_keys(place, github(**other), confirm, random, directory)
            except SystemExit as e:
                why = str(e)
                said.write("".join(traceback.format_exception(type(e), e, e.__traceback__)))
        text = said.getvalue()
        assert not any(form in text for x in vault.secrets for form in (b64(x), x.hex(), repr(x)[2:-1])), "a seed was shown"
        for folder, _, names in [*os.walk(directory or ""), *os.walk(vault.folder)]:
            for name in names:
                with open(os.path.join(folder, name), "rb") as f:
                    written = f.read()
                assert not any(form in written for x in vault.secrets for form in (x, b64(x).encode(), x.hex().encode(), x.hex().upper().encode())), f"a seed in {name}"
        return text, result, why

    def good(result, names, vault, old=()):
        """The files fit, each key has one item, and those in `old` are the ones from before."""
        keys, proof = result
        pairs = read_pairs(keys.encode())
        assert [(n, e) for n, e, _ in pairs] == [(role, ed[n]) for role, n in zip(("current", "spare"), names)]
        assert len(proof.splitlines()) == 2
        for verify in (paired_verify(program), crypto_verify):
            assert check_proofs(proof.encode(), pairs, verify)
        for (_, e, m), n in zip(pairs, names):
            mine = [i["fields"] for i in vault.items if i["fields"][0]["value"] == b64(e)]
            assert len(mine) == 1 and mine[0][1]["value"] == b64(m) and (m == ml[n]) == (n in old)
            assert ml_public(program, base64.b64decode(mine[0][2]["value"])) == m
        return pairs

    # The first time. After it, the same command makes nothing and shows the same keys.
    v = Vault()
    text, result, why = go(v)
    assert not why, why
    pairs = good(result, "AB", v)
    assert "account 'Mine' (acc), vault 'Private' (v)" in text
    assert v.before == [] and len(v.items) == 2 and all(x in text for x in result) and text.count("GETS A NEW") == 2
    line = record_line(2, "X.Y.Z", [(b64(e), digest(m)) for _, e, m in pairs])
    assert line in text
    was = json.dumps(v.items)
    text, again, why = go(v)
    assert not why and again[0] == result[0] and json.dumps(v.items) == was and v.before == ["ed25519", "ed25519", "mldsa65"] * 2 and "makes nothing new" in text
    # The public files are merged, and the release with them isn't out yet.
    merged = {"main": result[0].encode(), "record": record(first) + line.replace("X.Y.Z", "1.2.0")}
    assert go(v, **merged)[1][0] == result[0]
    assert "must name 1.2.1" in go(v, next_version="1.2.1", **merged)[2] and not v.asked
    for n in (0, 1):
        gone = Vault()
        gone.items = [i for k, i in enumerate(json.loads(was)) if k != n]
        for state in (merged, {"main": merged["main"]}, {"record": merged["record"]}):
            text, _, why = go(gone, **state)
            assert "is gone" in why and len(gone.items) == 1, why
    with tempfile.TemporaryDirectory() as d:
        result = go(Vault(), directory=d)[1]
        assert sorted(os.listdir(d)) == ["update-keys-check.txt", "update-keys.txt"], "something else in the folder"
        for name, x in zip(("update-keys.txt", "update-keys-check.txt"), result):
            with open(os.path.join(d, name), "rb") as f:
                assert f.read() == x.encode()
        v = Vault()
        assert "folder without" in go(v, directory=d)[2] and not v.items

    # Later. AB is in 1.2.0, BC in 1.3.0.
    at2 = dict(tag="v1.2.0", keys=texts("A", "B"), main=texts("A", "B"), record=record(first, second))
    at3 = dict(tag="v1.3.0", keys=texts("B", "C"), main=texts("B", "C"), record=record(first, second, third))
    for changed in (record(first, ("1.1.9", AB), third), record(first, ("1.2.0", [(b64(ed["A"]), digest(ml["D"])), pair("B")]), third), record(first, third)):
        v = Vault("BC", "BC")
        assert "changed the record" in go(v, **{**at3, "past": at3["record"], "record": changed})[2] and not v.asked
    some, all_ = "some copies can't take the new list", "everybody installs the next version by hand"
    for own, have, old, typed, state, count, words in (
            ("AB", "AB", "AB", "yes", at2, 2, "keeps the two signers"), ("BC", "AB", "B", "yes", at2, 3, "moves up"), ("AC", "AB", "A", "yes", at2, 3, "another spare"),
            ("BC", "", "", "yes", {}, 2, "moves up"), ("AC", "", "", "yes", {}, 2, "another spare"), ("BC", "B", "B", "yes", {}, 2, "moves up"),
            ("CD", "ABC", "C", some, at3, 4, "Glide 1.0.0 and later, before 1.2.0 (glide-update.txt)\n  Glide 1.2.0 and later, before 1.3.0 (glide-update-2.txt)\n\n"),
            ("CD", "AB", "", all_, at2, 4, "Glide 1.2.0 and later (glide-update-2.txt)")):
        v = Vault(own, have)
        text, result, why = go(v, typed, **state)
        assert not why and words in text and len(v.items) == count, (own, state.get("tag"), why, text)
        good(result, own, v, old)
        assert ("The new last line" in text) == (own != "AB")
        if typed != "yes":
            v = Vault(own, have)
            assert go(v, "yes", **state)[2] == "nothing was made" and len(v.items) == len(have)

    # Each of these stops before anything is made, and before a seed is asked for.
    def change(n=0, **other):
        return lambda v: v.items[n].update(other)

    def field(n, k, **other):
        return lambda v: v.items[n]["fields"][k].update(other)
    another = Vault("AB", ["A", "B2"])
    stops = {
        "nothing was made": [(Vault(), {"typed": t}) for t in ("", "no", "Yes", "yes please")],
        "is gone": [(Vault("AB", h), at2) for h in ("", "A", "B")] + [(Vault("BC", "A"), at2)],
        "is not the one in the release": [(another, at2), (Vault("BC", ["A", "B2"]), at2)],
        "can't follow those of": [(Vault("BA", "AB"), at2), (Vault("AB", "ABC"), at3), (Vault("CA", "ABC"), at3), (Vault("BA"), {}), (Vault("CB"), {}), (Vault("AA"), {})],
        "accounts of 1Password": [(Vault(), {"account": "nobody"})],
        "is not the one at its tag": [(Vault(), {"inside": bare_file + b"\n"}), (Vault("AB", "AB"), {**at2, "inside": texts("A", "B2")})],
        "has no key file": [(Vault(), {"inside": None})],
        "neither two complete pairs": [(Vault(), {"keys": x}) for x in (bare_file.splitlines(True)[0], bare_file.replace(b64(ed["B"]).encode(), b64(ed["C"]).encode()), texts("A") + bare_file.splitlines(True)[1])]
        + [(Vault(), {"main": b"rubbish\n"})],
        "is not a published release": [(Vault(), x) for x in ({"draft": True}, {"pre": True}, {"tag": "v1.2.0-rc.1"}, {"tag": "1.2.0"})],
        "is not on main": [(Vault(), {"status": "diverged"})],
        "attestation": [(Vault(), {"attested": False})],
        "the last line of": [(Vault("AB", "AB"), {**at2, "record": record(first)}), (Vault("AB", "AB"), {**at2, "record": record(first, ("1.2.0", AC))}), (Vault(), {"tag": "v0.9.0"})],
        "can't be read": [(Vault(), {"record": ""})]}
    wrong = {"another vault": change(vault={"id": "w"}), "in the archive": change(archived=True), "lost its tag": change(tags=[]), "2 items for one key": lambda v: v.add(ed["A"], ml["A"], seeds["A"]),
             "field “ed25519”": lambda v: v.items[0]["fields"].pop(0), "field “mldsa65”": lambda v: v.items[0]["fields"].pop(1)}
    more = {"lost its tag": [change(tags=[OnePassword.TAG + "/old"]), field(0, 0, value=b64(ed["D"]))], "2 items for one key": [lambda v: v.add(ed["A"], ml["B2"], seeds["B2"], vault={"id": "w"})],
            "field “ed25519”": [lambda v: v.items[0]["fields"].append(v.items[0]["fields"][0]), field(0, 0, type="CONCEALED")],
            "field “mldsa65”": [lambda v: v.items[0]["fields"].append(v.items[0]["fields"][1]), field(0, 1, value=b64(ml["A"][:-1])), field(0, 1, value=b64(ml["A"]) + "\n"), field(0, 1, value=None)]}
    for words, what in wrong.items():
        for spoil in [what, *more.get(words, [])]:
            for state in ({}, at2):  # a key that no release has, and one that is known
                v = Vault("AB", "AB")
                spoil(v)
                stops.setdefault(words, []).append((v, state))
    for words, cases in stops.items():
        for v, how in cases:
            was = json.dumps(v.items)
            why = go(v, **how)[2]
            assert words in why and json.dumps(v.items) == was and "seed" not in v.asked, (words, why)
    def breaks(step, count, how):
        left = [count]

        def hook(what):
            if what == step:
                left[0] -= 1
                if left[0] == 0:
                    raise how
        return hook

    # `op` fails at the search, and its error has private keys in it: `go` looks for them in all that is shown.
    v = Vault("AB", "AB")
    v.hook = breaks("list", 1, OSError("no"))
    assert "What it says isn't shown" in go(v)[2]
    v = Vault()
    v.accounts = ["acc", "other"]
    assert "acc (acc@example.com), other (other@example.com)" in go(v, account="shared.example")[2] and not v.items
    assert go(v, account="acc")[1]

    # It breaks off at each step of a run that makes both keys. The next run goes on, and there is never a second item.
    for step, count, how, kept in [(s, n, h, n - (s == "before")) for s in ("before", "made") for n in (1, 2) for h in (OSError("no"), KeyboardInterrupt())] + [("seed", 1, OSError("no"), 1), ("seed", 2, OSError("no"), 2)]:
        v = Vault()
        v.hook = breaks(step, count, how)
        text, result, why = go(v)
        assert result is None and why and len(v.items) == kept, (step, count, why)
        assert ("isn't clear" in why) == (step != "seed"), why
        if step != "seed":
            assert "a few minutes" in why and "this Mac" in why
        was, v.hook = json.dumps(v.items), lambda what: None
        text, result, why = go(v)
        if step == "before":
            assert all(x in why for x in ("ID unknown", "Wait an hour", "1Password.com", "mv ~/.glide-update/creating-* ~/Desktop/")), why
            assert len(v.items) == kept and "seed" not in v.asked
            os.rename(os.path.join(v.folder, "creating-" + ed["AB"[count - 1]].hex()), os.path.join(v.folder, "failed"))
            text, result, why = go(v)
        assert not why and len(v.items) == 2 and json.dumps(v.items).startswith(was[:-1]), (step, why)
        good(result, "AB", v)
    # 1Password shows a new item only after a while, or not in time.
    for patience, wants in ((3, ""), (9, "doesn't show it yet")):
        v, waited = Vault(), [0]

        def slow(what):
            if what == "made":
                v.items[-1]["hidden"], waited[0] = True, 0
            if what == "wait":
                waited[0] += 1
                v.items[-1]["hidden"] = waited[0] < patience
        v.hook = slow
        why = go(v)[2]
        assert wants in why and bool(why) == bool(wants) and len(v.items) == (1 if wants else 2), why
        if wants:
            why = go(v)[2]
            assert "no matching item" in why and "mv " not in why and len(v.items) == 1
            v.hook = lambda what: None
            v.items[0]["hidden"] = False
            assert go(v)[1] and len(v.items) == 2
    # The reply was lost. No other key, item, or unreadable local note allows a fresh start.
    v = Vault()
    with only_one(v.folder):
        assert "still running" in go(v)[2] and not v.items
    v.hook = breaks("made", 1, KeyboardInterrupt())
    assert "isn't clear" in go(v)[2]
    v.items[0]["hidden"] = True
    assert "no matching item" in go(v)[2] and len(v.items) == 1
    v.items[0]["hidden"] = False
    v.items[0]["fields"][1]["value"] = b64(ml["D"])
    why = go(v)[2]
    assert "no matching item" in why and "mv " not in why and "seed" not in v.asked
    note = os.path.join(v.folder, "creating-" + ed["A"].hex(), "item.json")
    for bad in (b"{", b"{}", None):
        os.unlink(note) if bad is None else write(note, bad)
        assert "creation note" in go(v)[2] and len(v.items) == 1 and "seed" not in v.asked
    v.own = "BC"
    assert "unfinished creation" in go(v)[2] and len(v.items) == 1
    v = Vault()
    assert go(v)[1]
    v.items[0]["id"] = "other"
    assert "no matching item" in go(v)[2] and "seed" not in v.asked
    # It keeps something else than it was given. This stops every later run too, and nothing is made in its place.
    for k, value, words in ((2, b64(seeds["D"]), "read back isn't the one"), (2, "x", "one field “seed”"), (1, b64(ml["D"]), "gives back something else")):
        v = Vault()

        def spoil(what):
            if what == "made":
                v.items[-1]["fields"][k]["value"] = value
        v.hook = spoil
        assert words in go(v)[2] and len(v.items) == 1
        v.hook = lambda what: None
        assert go(v)[2] and len(v.items) == 1
    v = Vault()
    v.hook = lambda what: what == "made" and v.items[-1].update(tags=[])
    assert "lost its tag" in go(v)[2] and "lost its tag" in go(v)[2] and len(v.items) == 1
    # Another run made one in the meantime.
    v = Vault()
    with mock.patch.object(OnePassword, "find", lambda self, e, n=iter((None, None, ("item", b""))): next(n)):
        assert "wasn't there before" in go(v)[2] and not v.items

    v = Vault()
    v.hook = breaks("made", 1, KeyboardInterrupt())
    why = go(v, store=Rehearsal)[2]
    assert "makes another item" in why and "Delete every rehearsal item" in why
    assert "Delete every rehearsal item" in go(v, store=Rehearsal)[0] and len(v.items) == 2
    v = Vault()
    text, _, why = go(v, store=Rehearsal)
    assert "account 'Mine' (acc), vault 'Private' (v)" in text
    assert not why and "works as expected" in text and [i["tags"] for i in v.items] == [[Rehearsal.TAG]] and Rehearsal.TITLE in v.items[0]["title"]
    assert go(v)[1] and len(v.items) == 3, "it is in nobody's way"
    assert go(Vault(), "no", store=Rehearsal)[2] == "nothing was made"

    # The files of this repository. A copy of the tool elsewhere has none.
    root = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
    if os.path.isdir(os.path.join(root, "packaging")):
        with open(os.path.join(root, RECORD), "rb") as f, open(os.path.join(root, KEYS), "rb") as g:
            record_here = read_record(f.read())
            assert record_here[0][0] == "1.0.0" and record_here[-1][1] == key_set(g.read(), "here"), "the record's last line is not the key file"
    print(f"new keys: {sum(map(len, stops.values()))} ways to stop, and breaking off at every step: OK")


def main():
    if sys.argv[1:2] == ["--vectors"]:
        v = vectors()  # Keep the existing file if this machine can't make the signatures.
        with open(sys.argv[2], "w", encoding="utf-8") as f:
            json.dump(v, f, ensure_ascii=False, indent=1)
            f.write("\n")
        return
    if sys.argv[1:] == ["--selftest"]:
        return selftest()
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    a = sub.add_parser("make")
    a.add_argument("--dir", required=True)
    a.add_argument("--changelog", required=True)
    a.add_argument("--number", type=int, default=int(time.time()))
    a.add_argument("--date", default=today())
    a.add_argument("version")
    a = sub.add_parser("release")
    k = a.add_mutually_exclusive_group(required=True)
    k.add_argument("--key", help="the file with the private key; it can have a password. - reads the private keys from standard input and asks nothing (for update-list.yml)")
    k.add_argument("--1password", dest="vault", action="store_true", help="the keys are the SSH keys “%s” and “%s” in 1Password" % (ITEMS[0][1], ITEMS[1][1]))
    a.add_argument("--account", help="which account of 1Password, by its address or ID; only needed if there are several")
    a.add_argument("--commit", help="the tag must be this commit")
    a.add_argument("--folder", default=FOLDER, help="where the signed lists are kept (%(default)s)")
    a.add_argument("--no-upload", action="store_true", help="leave the signed lists in this folder")
    a.add_argument("tag")
    a = sub.add_parser("publish")
    a.add_argument("--folder", default=FOLDER, help=argparse.SUPPRESS)
    a.add_argument("tag")
    a = sub.add_parser("hand-over")
    a.add_argument("--dir", required=True)
    a.add_argument("--commit", required=True)
    a.add_argument("--sum", required=True)
    a.add_argument("tag")
    a = sub.add_parser("programs")
    a.add_argument("--dir", required=True)
    a = sub.add_parser("program")
    a.add_argument("--keys", required=True, help="the program must have exactly these. The record is next to them")
    a.add_argument("program")
    a = sub.add_parser("fetch")
    a.add_argument("--dir", required=True)
    a.add_argument("--commit", help="the tag must be this commit")
    a.add_argument("--keys", help="the release must have exactly the keys in this file")
    a.add_argument("tag")
    a = sub.add_parser("to-sign")
    a.add_argument("list")
    a = sub.add_parser("wrap")
    a.add_argument("list")
    a.add_argument("signature")
    a = sub.add_parser("check")
    a.add_argument("--dir", required=True)
    a.add_argument("--keys", required=True)
    a.add_argument("version")
    a.add_argument("file")
    a.add_argument("second", nargs="?", help="glide-update-2.txt, if the key file has pairs")
    a = sub.add_parser("new-keys")
    a.add_argument("--1password", dest="vault", action="store_true", required=True, help="next to the SSH keys “%s” and “%s”" % (ITEMS[0][1], ITEMS[1][1]))
    a.add_argument("--account", help="which account of 1Password, by its address or ID; only needed if there are several")
    a.add_argument("--dir", help="also write the two public files into this folder")
    a.add_argument("--rehearse", action="store_true", help="only try 1Password out, with one worthless item")
    a = sub.add_parser("keys")
    a.add_argument("file")
    a.add_argument("own", nargs="?", help="it must have exactly the keys in this one")
    o = ap.parse_args()

    def read(p):
        with open(p, "rb") as f:
            return f.read()
    def public(p):
        return read_pairs(read(p)) or read_keys(read(p))
    out = sys.stdout.buffer
    if o.cmd == "make":
        out.write(make(o.dir, read(o.changelog).decode(), o.version, o.number, o.date))
    elif o.cmd == "release":
        no_core_dumps()  # before the first program is started
        piped = PipedKeys(sys.stdin.buffer.read()) if o.key == "-" else None
        store = (lambda: OnePassword(o.account)) if o.vault else None
        release(o.tag, piped or o.key, not o.no_upload, confirm=(lambda _: o.tag[1:]) if piped else input, commit=o.commit, folder=o.folder, store=store)
    elif o.cmd == "publish":
        publish(o.tag, folder=o.folder)
    elif o.cmd == "hand-over":
        hand_over(o.tag, o.commit, o.sum, o.dir)
    elif o.cmd == "programs":
        programs(o.dir)
    elif o.cmd == "program":
        with open(os.path.join(os.path.dirname(o.keys), os.path.basename(RECORD)), "rb") as f:
            number = len(read_record(f.read()))
        try_program(o.program, None, answer(read(o.keys), number))
        try_program(o.program, o.keys, answer(read(o.keys), number, result="format"))
    elif o.cmd == "fetch":
        payload, _, _ = fetch(o.tag, o.dir, o.commit, own=public(o.keys) if o.keys else None)
        with open(os.path.join(o.dir, "list.json"), "wb") as f:
            f.write(payload)
    elif o.cmd == "to-sign":
        out.write(message(read(o.list)))
    elif o.cmd == "wrap":
        done, signature = read(o.list), read(o.signature)
        out.write(wrap_paired(done, signature) if len(signature) == ML_SIGNATURE else wrap(done, signature))
    elif o.cmd == "check":
        try:
            pairs = read_pairs(read(o.keys))
            if bool(pairs) != bool(o.second):
                raise SystemExit("error: with pairs of keys it needs both lists, and with single keys only glide-update.txt")
            found = check(o.dir, [(n, e) for n, e, _ in pairs] or read_keys(read(o.keys)), o.version, o.file)
            if pairs:
                open_paired(read(o.second), pairs, paired_verify(paired_openssl()))
                if read(o.second)[ML_LINE:] != read(o.file):
                    raise SystemExit(f"error: {o.second} doesn't have {o.file} in it")
        except Refused as e:
            raise SystemExit(f"error: the apps would refuse this list ({e})")
        print(f"{o.file}: Glide {found['version']}, {len(found['notes'])} notes, signed by a key the apps know")
    elif o.cmd == "new-keys":
        no_core_dumps()  # before the first program is started
        if o.rehearse:
            with only_one(FOLDER):
                rehearse(Rehearsal(o.account))
        else:
            new_keys(OnePassword(o.account), directory=o.dir)
    elif o.cmd == "keys":
        keys = public(o.file)
        if len(keys) < 2:
            raise SystemExit(f"error: {o.file} has {len(keys)} of the two keys (docs/RELEASING.md, “The update key”)")
        if o.own:
            (same_pairs if len(keys[0]) == 3 else same_keys)(keys, public(o.own), o.file)
        print("keys: " + ", ".join(k[0] for k in keys) + (". They are yours." if o.own else ""))


if __name__ == "__main__":
    main()
