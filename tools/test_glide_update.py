#!/usr/bin/env python3
"""Releases whose list has two signatures, and `publish` (tools/glide_update.py), against stand-ins for GitHub, 1Password
and the finished programs. All keys are made here and thrown away. Needs OpenSSL 3.5 and `cryptography`.

`new-keys` and the format itself are in `glide_update.py --selftest`."""
import concurrent.futures, contextlib, hashlib, io, json, os, re, subprocess, sys, tempfile, time, traceback, types, zipfile
from unittest import mock

sys.dont_write_bytecode = True
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import glide_update as up
from glide_update import b64
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey

TOOL = os.path.abspath(up.__file__)
PROGRAM = up.paired_openssl()
DAY, OLD, NEW = 86400, "glide-update.txt", "glide-update-2.txt"

# --- keys --------------------------------------------------------------------------------------------------

ED = {n: Ed25519PrivateKey.generate() for n in "ABCD"}
ED_SEED = {n: k.private_bytes_raw() for n, k in ED.items()}
PUB = {n: k.public_key().public_bytes_raw() for n, k in ED.items()}
SEED = {n: os.urandom(32) for n in ("A", "B", "B2", "C", "D")}
ML = {n: up.ml_public(PROGRAM, x) for n, x in SEED.items()}
ROLES = ("current", "spare")
SECRETS = [form for x in (*ED_SEED.values(), *SEED.values()) for form in (x, b64(x).encode(), x.hex().encode(), repr(x)[2:-1].encode())]


def key_file(*names):
    return "".join(f"{role} {b64(PUB[n[0]])} {b64(ML[n])}\n" for role, n in zip(ROLES, names)).encode()


def proof(*names):
    return "".join(f"{b64(PUB[n[0]])} {b64(up.ml_sign(PROGRAM, SEED[n], PUB[n[0]], up.PAIR_CONTEXT))}\n" for n in names).encode()


def key_set(*names):
    return [(b64(PUB[n[0]]), hashlib.sha256(ML[n]).hexdigest()) for n in names]


BARE = [(b64(PUB[n]), None) for n in "AB"]
BARE_FILE = "".join(f"{role} {e}\n" for role, (e, _) in zip(ROLES, BARE)).encode()
PROOFS = {x: proof(*x) for x in ("AB", "BC", "AC", "CD")}


def signed(payload, ed, ml=None, over=None):
    """A list as somebody with these keys could make it."""
    inner = up.wrap(payload, ED[ed].sign(up.message(payload)))
    return inner, up.wrap_paired(inner, up.ml_sign(PROGRAM, SEED[ml or ed], over or inner, up.LIST_CONTEXT))


# --- the finished programs ---------------------------------------------------------------------------------

FAKE = f'''#!{sys.executable} -IB
"""A Glide that can only do --check-update-list, with the reference reader. Its keys are {{where}}."""
import json, os, sys
sys.dont_write_bytecode, sys.pycache_prefix = False, os.environ["PROGRAM_CACHE"]
sys.path.insert(0, {os.path.dirname(TOOL)!r})
import glide_update as up
program, keys = up.paired_openssl(), {{keys}}
pairs, version, name = up.read_pairs(keys), {{version!r}}, {{name!r}}
out = {{{{"file": name, "keys": [dict(name=n, ed25519=up.b64(e), mldsa65=m and up.b64(m)) for n, e, m in pairs or [(n, e, None) for n, e in up.read_keys(keys)]]}}}}
good = True
if sys.argv[2:]:
    data, memory = open(sys.argv[2], "rb").read(), up.Memory([n for n, _ in up.read_keys(keys)] if not pairs else [])
    try:
        import time
        verify = up.paired_verify(program)
        out["result"] = memory.look_paired(data, pairs, verify, version, int(time.time()) + 5) if pairs else memory.look(data, up.openssl_verify([(up.b64(k), k) for _, k in up.read_keys(keys)]), version, int(time.time()) + 5)
    except ValueError:  # Memory's order has names, the reader above has keys
        out["result"] = "newer"
    except up.Refused as e:
        out["result"], good = str(e), False
    if good:
        found = up.open_paired(data, pairs, verify) if pairs else up.open_list(data, up.openssl_verify([(up.b64(k), k) for _, k in up.read_keys(keys)]))
        out.update(version=found["version"], signer=found["key"], result=up.decide(found, version, 0, "", int(time.time()) + 5))
print(json.dumps(out))
sys.exit(not good)
'''


def mac_zip(version, keys, inside=None):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        for name, data in (("", None), ("Contents/", None), ("Contents/MacOS/", None), ("Contents/Resources/", None),
                           ("Contents/MacOS/Glide", FAKE.format(where="next to it", keys='open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../Resources/update-keys.txt"), "rb").read()',
                                                                version=version, name=NEW if up.read_pairs(keys) else OLD)),
                           ("Contents/Resources/update-keys.txt", keys if inside is None else inside)):
            i = zipfile.ZipInfo("Glide.app/" + name)
            i.create_system, i.external_attr = 3, (0o040755 if data is None else 0o100755) << 16
            z.writestr(i, data or b"")
    return out.getvalue()


def windows_zip(version, keys):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w") as z:
        z.writestr(zipfile.ZipInfo("Glide.exe"), FAKE.format(where="in it", keys=repr(keys), version=version, name=NEW if up.read_pairs(keys) else OLD))
        z.writestr(zipfile.ZipInfo("README.txt"), "Glide " + version)
    return out.getvalue()


# --- GitHub ------------------------------------------------------------------------------------------------

class Stop(BaseException):
    """The computer goes off."""


class GitHub:
    def __init__(self):
        self.commits, self.tags, self.releases, self.bytes, self.runs, self.attested, self.off_main = {}, {}, [], {}, [], set(), set()
        self.count, self.hook, self.asked, self.conclusion = 1000, lambda *what: None, [], "success"

    def id(self):
        self.count += 1
        return self.count

    def release(self, tag):
        return next(r for r in self.releases if r["tag_name"] == tag)

    def put(self, tag, name, data, state="uploaded"):
        """As GitHub does it: a file never changes, a new one takes its place."""
        r = self.release(tag)
        r["assets"] = [a for a in r["assets"] if a["name"] != name]
        if data is not None:
            n = self.id()
            self.bytes[n] = data
            r["assets"].append(dict(id=n, name=name, size=len(data), digest="sha256:" + hashlib.sha256(data).hexdigest(), state=state, updated_at=str(n), download_count=0))

    def get(self, tag, name):
        return next((self.bytes[a["id"]] for a in self.release(tag)["assets"] if a["name"] == name), None)

    def lists(self, tag):
        return {a["name"]: self.bytes[a["id"]] for a in self.release(tag)["assets"] if a["name"].startswith("glide-update")}

    def newest(self):
        return max((r for r in self.releases if not r["draft"] and not r["prerelease"]), key=lambda r: up.version_key(r["tag_name"][1:]))

    def build(self, version, keys, record, proof_file=b"", draft=True, mac=None):
        """What the release workflow leaves behind for a tag."""
        tag, sha = "v" + version, hashlib.sha1(version.encode() + os.urandom(4)).hexdigest()
        log = f"# Changelog\n\n## [{version}] - 2027-01-15\n\n### Added\n\n- Something in {version}.\n"
        self.commits[sha] = {"VERSION": version + "\n", "CHANGELOG.md": log, up.KEYS: keys, up.PROOF: proof_file, "tools/glide_update.py": open(TOOL, "rb").read()}
        if record is not None:
            self.commits[sha][up.RECORD] = record
        self.tags[tag] = sha
        self.releases.insert(0, dict(id=self.id(), tag_name=tag, draft=draft, prerelease=False, immutable=False, assets=[]))
        self.files(tag, keys, mac)
        return tag

    def files(self, tag, keys, mac=None):
        for name, data in ((f"Glide-{tag[1:]}-macos-universal.zip", mac or mac_zip(tag[1:], keys)), (f"Glide-{tag[1:]}-windows-x64.zip", windows_zip(tag[1:], keys)), ("SHA256SUMS", os.urandom(9))):
            self.put(tag, name, data)
            self.attested.add((hashlib.sha256(data).hexdigest(), tag, self.tags[tag]))

    def web(self, name):
        return self.get(self.newest()["tag_name"], name)

    def __call__(self, *a):
        self.asked.append(a)
        flag = lambda n: a[a.index(n) + 1] if n in a else None
        self.hook("ask", a)
        if a[:3] == ("api", "--method", "PATCH"):
            r = next(r for r in self.releases if a[3] == f"repos/{up.REPO}/releases/{r['id']}")
            assert a[4:] == ("-F", "draft=false", "-f", "make_latest=true"), a
            r["draft"] = False
            return b"{}"
        if a[0] == "api":
            path, _, query = a[1].removeprefix(f"repos/{up.REPO}/").partition("?")
            query = dict(x.split("=") for x in query.split("&")) if query else {}
            kind, _, rest = path.partition("/")
            if kind == "contents":
                ref = query["ref"]
                files = self.commits[self.tags[ref.removeprefix("refs/tags/")] if ref.startswith("refs/tags/") else ref]
                if rest not in files:
                    raise SystemExit(f"error: missing {rest}")
                return files[rest] if isinstance(files[rest], bytes) else files[rest].encode()
            if path.startswith("commits/refs/tags/"):
                return self.tags[path.removeprefix("commits/refs/tags/")].encode()
            if kind == "commits":
                assert rest in self.commits
                return b"2027-01-15  Release"
            if kind == "compare":
                return b"diverged" if rest.removeprefix("main...") in self.off_main else b"behind"
            if path == "releases":
                return json.dumps(self.releases).encode()
            if path.startswith("releases/tags/"):
                r = self.release(path.removeprefix("releases/tags/"))
                assert not r["draft"], "GitHub finds no draft by its tag"
                return json.dumps(r).encode()
            if path.startswith("releases/assets/"):
                assert "Accept: application/octet-stream" in a
                n = int(path.removeprefix("releases/assets/"))
                next(x for r in self.releases for x in r["assets"] if x["id"] == n)["download_count"] += 1
                return self.bytes[n]
            if path.startswith("releases/"):
                return json.dumps(next(r for r in self.releases if r["id"] == int(rest))).encode()
            assert path == f"actions/workflows/{up.CHECKER}/runs", a
            for x in self.runs:  # one that goes on is over at the next look
                was, x["status"] = x["status"], {"queued": "in_progress"}.get(x["status"], "completed")
                x["conclusion"] = self.conclusion if was == "in_progress" else x["conclusion"]
            return json.dumps({"workflow_runs": [x for x in self.runs if x["head_sha"] == query["head_sha"]]}).encode()
        tag = a[2]
        if a[:2] == ("release", "view"):
            r = self.newest() if tag == "--repo" else self.release(tag)
            return json.dumps({"tagName": r["tag_name"], "isDraft": r["draft"], "isPrerelease": r["prerelease"]}).encode()
        if a[:2] == ("release", "download"):
            with open(os.path.join(flag("--dir"), flag("--pattern")), "wb") as f:
                f.write(self.get(tag, flag("--pattern")))
        elif a[:2] == ("attestation", "verify"):
            assert "--deny-self-hosted-runners" in a and flag("--repo") == up.REPO and flag("--signer-workflow") == f"{up.REPO}/.github/workflows/release.yml"
            with open(tag, "rb") as f:
                if (hashlib.sha256(f.read()).hexdigest(), flag("--source-ref").removeprefix("refs/tags/"), flag("--source-digest")) not in self.attested:
                    raise SystemExit("error: gh attestation verify failed")
        elif a[:2] == ("release", "upload"):
            assert "--clobber" in a
            name = os.path.basename(a[3])
            self.hook("before", name)
            self.put(tag, name, None)
            self.hook("deleted", name)
            with open(a[3], "rb") as f:
                data = f.read()
            self.put(tag, name, data[:9], "starter")
            self.hook("half", name)
            self.put(tag, name, data)
            self.hook("uploaded", name)
        else:
            assert a[:3] == ("workflow", "run", up.CHECKER), a
            self.run(flag("--ref"), flag("-f").removeprefix("files="))
        return b""

    def run(self, tag, total, **other):
        self.runs.append({"id": self.id(), "path": f".github/workflows/{up.CHECKER}@{tag}", "event": "workflow_dispatch", "head_sha": self.tags[tag], "head_branch": tag, "status": "queued",
                          "conclusion": None, "display_title": f"Update check {tag} {total}", "html_url": "https://run.example", "repository": {"full_name": up.REPO}, **other})


# --- 1Password ---------------------------------------------------------------------------------------------

class Vault:
    """`op` for two SSH keys and their partners. `private`: which private halves it was asked for."""
    def __init__(self, *names, ed=None, ml=None):
        self.names, self.ed, self.ml, self.private = names, ed or {}, ml or {}, []

    def __call__(self, *a, input=None):
        flag = lambda n: a[a.index(n) + 1] if n in a else None
        s = lambda *parts: b"".join(len(x).to_bytes(4, "big") + x for x in parts)
        if a[:2] == ("account", "list"):
            return json.dumps([{"url": "a.example", "account_uuid": "acc", "user_uuid": "u"}]).encode()
        assert flag("--account") == "acc"
        if a[0] == "read":
            n, what = re.fullmatch(r"op://v/i(\d)/(.*)", a[1]).groups()
            pub = PUB[self.names[int(n)][0]]
            if what == "public key":
                return f"ssh-ed25519 {b64(s(b'ssh-ed25519', pub))}\n".encode()
            assert what == "private key?ssh-format=openssh"
            self.private.append(("ed25519", self.names[int(n)]))
            seed = ED_SEED[self.ed.get(self.names[int(n)], self.names[int(n)])[0]]
            blob = b"openssh-key-v1\0" + s(b"none", b"none", b"") + b"\0\0\0\1" + s(s(b"ssh-ed25519", pub), b"1234" * 2 + s(b"ssh-ed25519", pub, seed + pub, b"") + bytes(range(1, 6)))
            kind = "OPENSSH PRIVATE KEY"  # not in one piece with the dashes: the check for secrets takes that for a real one
            return "\n".join([f"-----BEGIN {kind}-----", *re.findall(".{1,70}", b64(blob)), f"-----END {kind}-----", ""]).encode()
        items = [dict(id=f"m{n}", title=up.OnePassword.TITLE + b64(PUB[x[0]])[:8], vault={"id": "v"}, tags=[up.OnePassword.TAG]) for n, x in enumerate(self.names) if self.ml.get(x) != "none"]
        if a[:2] == ("item", "list"):
            return json.dumps([dict(id=f"i{n}", title=t, vault={"id": "v"}) for n, (_, t) in enumerate(up.ITEMS)] if flag("--categories") == "SSH Key" else items if flag("--tags") else []).encode()
        assert a[:2] == ("item", "get") and a[2][0] == "m" and flag("--vault") == "v"
        name, label = self.names[int(a[2][1])], flag("--fields").removeprefix("label=")
        if label == "seed":
            self.private.append(("mldsa65", name))
        value = {"ed25519": PUB[name[0]], "mldsa65": ML[name], "seed": SEED[self.ml.get(name, name)]}[label]
        return json.dumps(dict(label=label, type="CONCEALED" if label == "seed" else "STRING", value=b64(value))).encode()


# --- running the commands ------------------------------------------------------------------------------------

started = subprocess.run
real_verify, verified = up.paired_verify, {}


def verify_once(program):
    """What openssl said about a signature is asked only once. The same bytes always get the same answer."""
    verify = real_verify(program)

    def cached(key, sig, msg, context=None):
        k = hashlib.sha256(repr((key, sig, msg, context)).encode()).digest()
        if k not in verified:
            verified[k] = verify(key, sig, msg, context)
        return verified[k]
    return cached


now = [time.time()]


def clean(*what):
    for x in what:
        x = x if isinstance(x, bytes) else str(x).encode("utf-8", "backslashreplace")
        assert not any(form in x for form in SECRETS), "a private key was shown or written"


def scan(folder):
    for at, _, names in os.walk(folder):
        for name in names:
            with contextlib.suppress(FileNotFoundError), open(os.path.join(at, name), "rb") as f:
                clean(f.read())


def guarded(cmd, **how):
    """In the place of subprocess.run: no private key in an argument, the environment or a file, whatever is started."""
    clean(repr(cmd), repr(dict(how.get("env") or os.environ)))
    scan(tempfile.gettempdir())
    return started(cmd, **how)


class World:
    """A GitHub with 1.0.0's and 1.1.1's key set out, and the folder of the maintainer."""
    def __init__(self, tmp):
        self.hub, self.folder, self.answers, self.said = GitHub(), tempfile.mkdtemp(dir=tmp), None, ""
        self.record = "# Test\n" + up.record_line(1, "1.0.0", BARE)
        self.hub.build("1.1.1", BARE_FILE, None, draft=False)
        self.published("1.1.1", "A", now[0] - 100 * DAY)

    def published(self, version, by, number):
        """A release with one signature, as it was made before all this."""
        with tempfile.TemporaryDirectory() as d:
            for a in self.hub.release("v" + version)["assets"]:
                up.write(os.path.join(d, a["name"]), self.hub.bytes[a["id"]])
            payload = up.make(d, self.hub.commits[self.hub.tags["v" + version]]["CHANGELOG.md"], version, int(number), "2027-01-01")
        self.hub.put("v" + version, OLD, signed(payload, by)[0])

    def draft(self, version, names, line=True, **other):
        if line:
            self.record += up.record_line(self.record.count("glide-update"[:12]) + 1, version, key_set(*names))
        return self.hub.build(version, **{"keys": key_file(*names), "record": self.record, "proof_file": PROOFS["".join(names)], **other})

    def do(self, f, *a, typed=None, **how):
        """Runs a command. "": it went through. Else: why it stopped. `typed`: the answers, else those it asks for."""
        said, typed = io.StringIO(), iter(typed) if typed is not None else None
        self.questions = []

        def confirm(question):
            self.questions.append(question)
            return next(typed) if typed else re.search(r"“(.*)”|Type (\S+): $", question).group(1) or re.search(r"Type (\S+): $", question).group(1)
        with contextlib.redirect_stdout(said), contextlib.redirect_stderr(said), mock.patch.object(subprocess, "run", guarded), \
                mock.patch.dict(vars(up), {"ORIGINAL_KEYS": tuple(zip(ROLES, (e for e, _ in BARE))), "paired_openssl": lambda: PROGRAM, "served": self.hub.web, "paired_verify": verify_once}), \
                mock.patch.object(time, "time", lambda: now[0]), mock.patch.object(time, "sleep", lambda s: None):
            try:
                f(*a, confirm=confirm, ask=self.hub, folder=self.folder, **how)
                why = ""
            except (SystemExit, Stop) as e:
                why = str(e) or "stopped"
                said.write("".join(traceback.format_exception(type(e), e, e.__traceback__)))
        self.said = said.getvalue()
        clean(self.said)
        scan(self.folder)
        return why

    def sign(self, tag, *names, vault=None, **how):
        self.vault = vault or Vault(*names)
        return self.do(up.release, tag, None, store=lambda: up.OnePassword(ask=self.vault), **how)

    def publish(self, tag, **how):
        return self.do(up.publish, tag, web=self.hub.web, wait=lambda s: None, **how)

    def out(self, tag, *names):
        """Signed and published, the whole way."""
        now[0] += 3600
        assert not (why := self.sign(tag, *names)), why
        assert self.vault.private == [("ed25519", names[0]), ("mldsa65", names[0])], self.vault.private
        assert not (why := self.publish(tag)), why
        assert not self.hub.release(tag)["draft"]


SETS = {"1.1.1": (1, "AB"), "1.2.0": (2, "AB"), "1.3.0": (3, "BC"), "1.3.1": (3, "BC"), "1.4.0": (4, "CD")}


def way(hub, version, when=0, sets=SETS):
    """An installed copy that updates itself as long as it can, with what is under /latest/: its versions, and what the last list said."""
    memory, out = up.Memory([]), [version]
    while True:
        number, names = sets[version]
        data, pairs = hub.web(up.list_name(number)), [(n, PUB[n[0]], ML[n]) for n in names]
        verify = verify_once(PROGRAM)
        try:
            if number == 1:
                memory.order = [b64(e) for _, e, _ in pairs]
                result = memory.look(data, lambda sig, msg: next((b64(e) for _, e, _ in pairs if verify(e, sig, msg)), None), version, now[0] + when)
            else:
                result = memory.look_paired(data, pairs, verify, version, now[0] + when)
        except up.Refused as e:
            return out, str(e)
        if result != "newer":
            return out, result
        version = json.loads(data.split(b"\n", 1 if number == 1 else 2)[-1])["version"]
        assert not hub.release("v" + version)["draft"]
        out.append(version)


# --- tests ---------------------------------------------------------------------------------------------------

def with_key_folder(test):
    """Keep test keys outside the folder scanned for leaks, and remove them even on failure."""
    def run(tmp):
        with tempfile.TemporaryDirectory(dir=os.path.dirname(tmp)) as d:
            return test(tmp, d)
    run.__name__ = test.__name__
    return run


def test_shipped_keys(tmp):
    """A checkout, before any tag, remote or signing key is available."""
    os.mkdir(os.path.join(tmp, "packaging"))
    os.mkdir(os.path.join(tmp, "tools"))
    tool = os.path.join(tmp, "tools", "glide_update.py")
    with open(TOOL, "rb") as f:
        up.write(tool, f.read())
    up.write(os.path.join(tmp, "tools", "release.sh"), b"")
    put = lambda name, data: up.write(os.path.join(tmp, name), data)
    put(up.KEYS, BARE_FILE)
    for cmd in (["release", "v1.2.0", "--key", "-"], ["publish", "v1.2.0"]):
        r = started([sys.executable, "-IB", tool, *cmd], input=b"", capture_output=True, env={**os.environ, "PATH": ""})
        assert r.returncode == 1 and b"two complete Ed25519 and ML-DSA-65 pairs" in r.stderr, r
    original = tuple(zip(ROLES, (e for e, _ in BARE)))
    record = up.record_line(1, "1.0.0", BARE).encode()
    with mock.patch.object(up, "ORIGINAL_KEYS", original):
        def rejected(why):
            try:
                up.shipped_keys(tmp)
            except SystemExit as e:
                assert why in str(e), e
                return
            raise AssertionError(why)
        put(up.KEYS, key_file("A", "B"))
        put(up.RECORD, record)
        rejected("last line")
        put(up.RECORD, record + up.record_line(2, "1.2.0", key_set("A", "B")).encode())
        rejected(up.PROOF)
        for bad in (PROOFS["AC"], proof("B", "A"), proof("A", "B2")):
            put(up.PROOF, bad)
            rejected("must prove")
        put(up.PROOF, PROOFS["AB"])
        up.shipped_keys(tmp)
        put(up.KEYS, key_file("A", "C"))
        rejected("last line")
        put(up.RECORD, record + up.record_line(2, "1.2.0", key_set("A", "C")).encode())
        rejected("keep the Ed25519 keys")


@with_key_folder
def test_incomplete_pairs(tmp, d):
    """Even an exact copy of 1.1.1's key file cannot authorize a release."""
    pem = os.path.join(d, "current.pem")
    lines = BARE_FILE.splitlines(True)
    pair = key_file("A", "B").splitlines(True)
    good = lambda w, **k: w.hub.build("1.2.0", **{"keys": BARE_FILE, "record": w.record, **k})
    w = World(tmp)
    for invoke in (lambda: w.sign("v1.1.1", "A", "B"), lambda: w.publish("v1.1.1")):
        assert "two complete Ed25519 and ML-DSA-65 pairs" in invoke() and not w.questions and not w.hub.runs
    others = {"exact old keys": BARE_FILE, "another spare": lines[0] + f"spare {b64(PUB['C'])}\n".encode(), "the other order": lines[1] + lines[0], "another name": BARE_FILE.replace(b"spare", b"other"), "one key": lines[0],
              "three keys": BARE_FILE + f"late {b64(PUB['C'])}\n".encode(), "only the first converted": pair[0] + lines[1], "only the second": lines[0] + pair[1], "one pair": pair[0], "nothing": b"# Later\n"}
    for why, keys in others.items():
        for command in (lambda w: w.do(up.release, "v1.2.0", pem), lambda w: w.sign("v1.2.0", "A", "B"), lambda w: w.publish("v1.2.0")):
            w = World(tmp)
            good(w, keys=keys)
            w.published("1.2.0", "A", now[0])
            before = w.hub.lists("v1.2.0")
            assert "two complete Ed25519 and ML-DSA-65 pairs" in command(w) and w.hub.lists("v1.2.0") == before and w.hub.release("v1.2.0")["draft"], why
    # A release has both lists already, and then a tag with the old key file: nothing in the release or a missing field makes that right.
    w = World(tmp)
    w.out(w.draft("1.2.0", "AB"), "A", "B")
    w.hub.build("1.3.0", BARE_FILE, w.record)
    w.published("1.3.0", "A", now[0])
    assert "two complete Ed25519 and ML-DSA-65 pairs" in w.publish("v1.3.0"), w.said
    return len(others)


def test_release(tmp):
    """The first release with pairs, all the way, and each thing that can be wrong before the signature, alone."""
    w = World(tmp)
    tag = w.draft("1.2.0", "AB")
    w.out(tag, "A", "B")
    lists = w.hub.lists(tag)
    assert sorted(lists) == [NEW, OLD] and lists[NEW][up.ML_LINE:] == lists[OLD]
    assert way(w.hub, "1.1.1") == (["1.1.1", "1.2.0"], "current") and way(w.hub, "1.2.0") == (["1.2.0"], "current")
    assert [q for q in w.questions] == ["Publish it for everybody? Type 1.2.0: "]
    # What was there before and what is there now stay on the computer.
    place, = [os.path.join(w.folder, n) for n in os.listdir(w.folder) if n.startswith("v")]
    assert sorted(os.listdir(place)) == ["done", "last", "new"] and sorted(os.listdir(os.path.join(place, "new"))) == [NEW, OLD] and not os.listdir(os.path.join(place, "last"))

    def commit(w):
        return w.hub.commits[w.hub.tags["v1.2.0"]]

    def files(**what):
        return lambda w: commit(w).update({{"keys": up.KEYS, "record": up.RECORD, "proof": up.PROOF, "version": "VERSION"}[k]: v for k, v in what.items()})
    line = lambda *names, v="1.2.0", n=2: up.record_line(n, v, key_set(*names))
    first = "# Test\n" + up.record_line(1, "1.0.0", BARE)
    pa, pb = PROOFS["AB"].splitlines(True)

    def second_draft(w):
        w.hub.releases.append({**w.hub.release("v1.2.0"), "id": 7})

    def newer(w, version="1.2.1"):
        w.hub.build(version, BARE_FILE, first, draft=False)
        w.published(version, "A", now[0] - DAY)

    def other_zip(kind):
        return lambda w: w.hub.put("v1.2.0", f"Glide-1.2.0-{kind}.zip", {"macos-universal": mac_zip, "windows-x64": windows_zip}[kind]("1.2.0", key_file("A", "B2")))
    stops = {
        "the proof is missing": (files(proof=b""), "belong together"), "a proof of another pair": (files(proof=pa + proof("B2")), "belong together"), "the proofs in the other order": (files(proof=pb + pa), "belong together"),
        "new spare during the switch": (files(keys=key_file("A", "C"), proof=PROOFS["AC"], record=first + line("A", "C")), "keep the Ed25519 keys"),
        "the spare signs": (files(keys=key_file("B", "A"), proof=proof("B", "A"), record=first), "can't follow"),
        "no line in the record": (files(record=first), "must be its key set"), "another set in the record": (files(record=first + line("A", "B2")), "must be its key set"),
        "a line too early": (files(record=first + line("A", "B", v="1.1.2")), "from 1.1.2 to 1.2.0"),
        "a line from later": (files(record=first + line("A", "B", v="1.2.1")), "from 1.2.1 to 1.2.0"),
        "two new lines": (files(record=first + line("A", "C", v="1.1.2") + line("A", "D", n=3), keys=key_file("A", "D"), proof=proof("A", "D")), "append at most one line"),
        "the record lost a line": (files(record="# Test\n"), "can't be read"),
        "another set was published": (lambda w: (w.hub.commits[w.hub.tags["v1.1.1"]].update({up.KEYS: key_file("A", "B2")}), w.hub.files("v1.1.1", key_file("A", "B2"))), "is not the key set that is in"),
        "the package of the last release has other keys": (lambda w: w.hub.files("v1.1.1", BARE_FILE, mac_zip("1.1.1", BARE_FILE, key_file("A", "B"))), "is not the one at its tag"),
        "the package of the last release is a strange one": (lambda w: w.hub.files("v1.1.1", BARE_FILE, strange()), "the Mac download of v1.1.1"),
        "not on main": (lambda w: w.hub.off_main.add(w.hub.tags["v1.2.0"]), "is not on main"), "another VERSION": (files(version="1.2.1"), "VERSION at"),
        "two drafts": (second_draft, "2 releases"), "a newer version is out": (newer, "is out already"), "a pre-release": (lambda w: w.hub.release("v1.2.0").update(prerelease=True), "pre-release"),
        "a list that nobody reads": (lambda w: w.hub.put("v1.2.0", "glide-update-3.txt", b"x"), "no key set reads"),
        "another Mac file": (other_zip("macos-universal"), "attestation"), "another Windows file": (other_zip("windows-x64"), "attestation"),
        "no Windows file": (lambda w: w.hub.put("v1.2.0", "Glide-1.2.0-windows-x64.zip", None), "has no Glide-1.2.0-windows-x64.zip"),
        "GitHub gives another file": (lambda w: w.hub.bytes.update({a["id"]: b"x" * a["size"] for a in w.hub.release("v1.2.0")["assets"] if "windows" in a["name"]}), "something else"),
        "the clock is behind": (lambda w: w.published("1.1.1", "A", now[0] + DAY), "at the same time or later"), "the same second": (lambda w: w.published("1.1.1", "A", int(now[0])), "at the same time or later")}

    def strange():
        out = io.BytesIO(mac_zip("1.1.1", BARE_FILE))
        with zipfile.ZipFile(out, "a") as z:
            z.writestr("../x", "x")
        return out.getvalue()
    late = ("the clock is behind", "the same second")
    for why, (spoil, words) in stops.items():
        w = World(tmp)
        w.draft("1.2.0", "AB")
        spoil(w)
        before = w.hub.lists("v1.2.0")
        said = w.sign("v1.2.0", "A", "B")
        assert words in said, (why, said, w.said)
        assert (why in late or not w.vault.private) and w.hub.lists("v1.2.0") == before and not [n for n in os.listdir(w.folder) if n.startswith("v")], why

    # The keys in 1Password must be those in the release, and in the same order. Its private half is asked for last.
    vaults = {"another spare": (Vault("A", "C"), "are not yours"), "the other order": (Vault("B", "A"), "are not yours"), "another partner": (Vault("A", "B2"), "are not yours"),
              "a partner is gone": (Vault("A", "B", ml={"B": "none"}), "has no ML-DSA-65 key for “spare”"),
              "not confirmed": (Vault("A", "B"), "not signed"), "another Ed25519 key": (Vault("A", "B", ed={"A": "B"}), "than the first one"), "another ML-DSA-65 key": (Vault("A", "B", ml={"A": "B"}), "would refuse")}
    for why, (vault, words) in vaults.items():
        w = World(tmp)
        w.draft("1.2.0", "AB")
        said = w.sign("v1.2.0", vault=vault, typed=["yes"] if why == "not confirmed" else None)
        assert words in said and not w.hub.lists("v1.2.0") and bool(vault.private) == why.startswith("another ") * ("not yours" not in words), (why, said)
    # Only openssl fails.
    w = World(tmp)
    w.draft("1.2.0", "AB")
    with mock.patch.object(up, "_pkeyutl", lambda *a, real=up._pkeyutl, **k: real(*a, **k) if "signature" in k else exec("raise subprocess.CalledProcessError(1, ['openssl'], b'', b'x')", {"subprocess": subprocess})):
        assert "didn't make both" in w.sign("v1.2.0", "A", "B") and not w.hub.lists("v1.2.0")
    # GitHub doesn't say the SHA-256 of a file, and the download breaks off.
    w = World(tmp)
    w.draft("1.2.0", "AB")
    a = next(a for a in w.hub.release("v1.2.0")["assets"] if "windows" in a["name"])
    a["digest"], w.hub.bytes[a["id"]] = None, w.hub.bytes[a["id"]][:-1]
    assert "something else" in w.sign("v1.2.0", "A", "B")
    # What is uploaded is looked at again.
    w = World(tmp)
    w.draft("1.2.0", "AB")
    w.hub.hook = lambda what, name: what == "uploaded" and w.hub.put("v1.2.0", name, b"something else")
    assert "isn't what was uploaded" in w.sign("v1.2.0", "A", "B")
    # Two at once.
    with up.only_one(w.folder):
        assert "still running" in w.sign("v1.2.0", "A", "B") and "still running" in w.publish("v1.2.0")
    return len(stops) + len(vaults)


@with_key_folder
def test_other_ways(tmp, d):
    """Keys in files, on standard input as in update-list.yml, and --no-upload: the same lists and the same checks."""
    from cryptography.hazmat.primitives import serialization as s
    ed = lambda n: ED[n].private_bytes(s.Encoding.PEM, s.PrivateFormat.PKCS8, s.NoEncryption())
    ml = lambda n: started([PROGRAM, "pkey", "-inform", "DER"], input=up.ml_private(SEED[n]), capture_output=True, check=True).stdout
    SECRETS.extend(b"".join(x(n).splitlines()[1:-1])[-44:] for x in (ed, ml) for n in "AB")
    file, partner = os.path.join(d, "current.pem"), os.path.join(d, "current-mldsa65.pem")

    def place(own=key_file("A", "B"), a=ed("A"), m=ml("A")):
        for path, data in ((file, a), (partner, m), (os.path.join(d, "public.txt"), own)):
            if data is None:
                os.path.exists(path) and os.unlink(path)
            else:
                up.write(path, data)
        return file
    for why, key, words in (("files", lambda: place(), ""), ("one file", lambda: place(m=None), "needs both signatures"), ("another public.txt", lambda: place(own=key_file("A", "B2")), "not yours"),
                            ("half a public.txt", lambda: place(own=BARE_FILE), "two complete pairs"), ("the spare's file", lambda: place(a=ed("B")), "than the first one"), ("the spare's partner", lambda: place(m=ml("B")), "would refuse"),
                            ("piped", lambda: up.PipedKeys(ed("A") + b"\n" + ml("A") + b"\n"), ""), ("one key piped", lambda: up.PipedKeys(ed("A") + b"\n\n"), "needs both signatures"),
                            ("the wrong way round", lambda: up.PipedKeys(ml("A") + ed("A")), "has 64 bytes"), ("the spare piped", lambda: up.PipedKeys(ed("B") + ml("B")), "than the first one"),
                            ("rubbish", lambda: up.PipedKeys(b"-----BEGIN PRIVATE KEY-----\nabcd\n-----END PRIVATE KEY-----\n" * 2), "can't read")):
        w = World(tmp)
        tag = w.draft("1.2.0", "AB")
        said = w.do(up.release, tag, key())
        assert said == words == "" or words and words in said, (why, said)
        assert sorted(w.hub.lists(tag)) == ([] if words else [NEW, OLD]), why
        assert words or not w.publish(tag), w.said
    try:
        up.PipedKeys(b"\n\n")
        raise AssertionError("no key")
    except SystemExit:
        pass
    # A two-field tag fails even if both secrets are supplied.
    for more in (b"", ml("A")):
        w = World(tmp)
        w.hub.build("1.2.0", BARE_FILE, w.record)
        assert "two complete Ed25519 and ML-DSA-65 pairs" in w.do(up.release, "v1.2.0", up.PipedKeys(ed("A") + more), commit=w.hub.tags["v1.2.0"]) and not w.hub.lists("v1.2.0")
        assert "not " + "cd" * 20 in w.do(up.release, "v1.2.0", up.PipedKeys(ed("A")), commit="cd" * 20)
    # --no-upload: both files or none. Without the option, the same command uploads those and signs nothing.
    here, there = os.getcwd(), tempfile.mkdtemp(dir=tmp)
    w = World(tmp)
    tag = w.draft("1.2.0", "AB")
    os.chdir(there)
    try:
        assert "would refuse" in w.sign(tag, vault=Vault("A", "B", ml={"A": "B"}), upload=False) and not os.listdir(there)
        assert not w.sign(tag, "A", "B", upload=False), w.said
    finally:
        os.chdir(here)
    assert sorted(os.listdir(there)) == [NEW, OLD] and not w.hub.lists(tag)
    assert not w.sign(tag, "A", "B") and not w.vault.private
    for name, data in w.hub.lists(tag).items():
        with open(os.path.join(there, name), "rb") as f:
            assert f.read() == data
    # The steps one by one, for a key on a computer without a network.
    out = tempfile.mkdtemp(dir=tmp)
    with mock.patch.dict(vars(up), {"paired_openssl": lambda: PROGRAM, "ORIGINAL_KEYS": tuple(zip(ROLES, (e for e, _ in BARE)))}), mock.patch.object(time, "time", lambda: now[0]):
        payload, pairs, _ = up.fetch(tag, out, ask=w.hub, own=up.read_pairs(key_file("A", "B")))
        for own in (key_file("A", "B2"), BARE_FILE):
            try:
                up.fetch(tag, tempfile.mkdtemp(dir=tmp), ask=w.hub, own=up.read_pairs(own))
                raise AssertionError("other keys")
            except SystemExit as e:
                assert "not yours" in str(e)
    (inner, outer), (_, other) = signed(payload, "A"), signed(payload, "A", "B")
    for name, data in (("keys", key_file("A", "B")), ("bare", BARE_FILE), ("list", payload), ("s1", up.base64.b64decode(inner[len(up.MAGIC) + 1:].split(b"\n")[0])), ("s2", up.base64.b64decode(outer[len(up.LIST_CONTEXT) + 1:up.ML_LINE - 1])),
                       ("one", inner), ("two", outer), ("wrong", other), ("mixed", signed(payload[:-1] + b" \n", "A")[1])):
        up.write(os.path.join(out, name), data)
    p = lambda n: os.path.join(out, n)
    run = lambda *a: started([sys.executable, "-IB", TOOL, *a], capture_output=True)
    assert run("wrap", p("list"), p("s1")).stdout == inner and run("wrap", p("one"), p("s2")).stdout == outer
    check = lambda keys, *files: run("check", "--dir", out, "--keys", p(keys), "1.2.0", *map(p, files))
    assert check("keys", "one", "two").returncode == 0 and check("bare", "one").returncode != 0, check("keys", "one", "two").stderr
    for keys, *files in (("keys", "one"), ("bare", "one", "two"), ("keys", "one", "wrong"), ("keys", "one", "mixed"), ("keys", "one", "one")):
        assert check(keys, *files).returncode != 0, (keys, files)
    assert b"They are yours" in run("keys", p("keys"), p("keys")).stdout and run("keys", p("keys"), p("bare")).returncode == 1
    # The commands that read a private key leave no core dump: before the first program is started, the limits are 0.
    with tempfile.TemporaryDirectory() as b:
        # The reviewed standalone copy runs away from the checkout.
        tool = os.path.join(b, "glide_update.py")
        with open(TOOL, "rb") as f:
            up.write(tool, f.read())
        for name in ("op", "gh"):
            up.write(os.path.join(b, name), b'#!/bin/sh\n(ulimit -Sc; ulimit -Hc) > "$0.limits"\nexit 1\n')
            os.chmod(os.path.join(b, name), 0o755)
        for how, stdin in ((["--1password"], b""), (["--key", file], b""), (["--key", "-"], ed("A"))):
            r = started(["sh", "-c", 'ulimit -Sc "$(ulimit -Hc)"; exec "$@"', "sh", sys.executable, "-IB", tool, "release", "v1.2.0", *how], env={**os.environ, "PATH": b + os.pathsep + os.environ["PATH"]}, input=stdin, capture_output=True)
            assert r.returncode == 1, r
            with open(os.path.join(b, "gh.limits")) as f:
                assert f.read() == "0\n0\n", "a program that is started could leave a core dump"
            os.unlink(f.name)


def breaks(w, step, count):
    """The computer goes off at the `count`th time that this happens."""
    left = [count]

    def hook(what, name):
        if what == step or (step == "again" and what == "ask" and name[0] == "api" and re.search(r"/releases/\d+$", name[1])):
            left[0] -= 1
            if left[0] == 0:
                raise Stop
    w.hub.hook = hook
    return left


def test_breaking_off(tmp, renewal=False):
    """An upload breaks off at every step. The same command again ends with the same two files, without a new signature."""
    count = 0
    for renewal in (renewal,):
        for step in ("before", "deleted", "half", "uploaded", "again"):
            for n in range(1, 9):
                w = World(tmp)
                tag = w.draft("1.2.0", "AB")
                old = {}
                if renewal:
                    w.out(tag, "A", "B")
                    old = w.hub.lists(tag)
                    now[0] += 400 * DAY
                    assert way(w.hub, "1.2.0") == (["1.2.0"], "old")
                left = breaks(w, step, n)
                why = w.sign(tag, "A", "B")
                w.hub.hook = lambda *a: None
                if left[0] > 0:
                    assert not why, why
                    break
                assert why == "stopped" and len(w.vault.private) == 2
                count += 1
                place = max((os.path.join(w.folder, x) for x in os.listdir(w.folder) if x.startswith("v")), key=lambda p: int(p.rpartition("-")[2]))
                new, last = ({x: open(os.path.join(place, part, x), "rb").read() for x in os.listdir(os.path.join(place, part))} for part in ("new", "last"))
                assert sorted(new) == [NEW, OLD] and last == old and not os.path.exists(os.path.join(place, "done"))
                if not renewal and len(w.hub.lists(tag)) < 2 or step in ("deleted", "half"):
                    assert w.publish(tag), "published without its lists"
                now[0] += 60
                assert not (why := w.sign(tag, "A", "B")), why
                assert not w.vault.private and not w.questions and w.hub.lists(tag) == new, (renewal, step, n)
                if not renewal:
                    assert not w.publish(tag), w.said
                assert way(w.hub, "1.1.1") == (["1.1.1", "1.2.0"], "current") and way(w.hub, "1.2.0") == (["1.2.0"], "current")
                # Done. After it, a draft would stay as it is, and a published list is renewed with new signatures.
                now[0] += 60
                assert not w.sign(tag, "A", "B") and len(w.vault.private) == 2 and not set(new.values()) & set(w.hub.lists(tag).values())
            else:
                raise AssertionError("it never gets to the end")
    assert count == 12, count
    return count


def test_breaking_off_a_renewal(tmp):
    return test_breaking_off(tmp, True)


def test_sync(tmp):
    """Every saved file and directory reaches disk before the rename, then the parent before upload."""
    w = World(tmp)
    tag = w.draft("1.2.0", "AB")
    w.out(tag, "A", "B")
    now[0] += DAY
    synced, fsync, rename = [], os.fsync, os.rename

    def sync(fd):
        fsync(fd)
        synced.append(os.fstat(fd).st_ino)

    def move(src, dest):
        for root, _, files in os.walk(src):
            for path in [root, *(os.path.join(root, f) for f in files)]:
                assert os.stat(path).st_ino in synced, path
        rename(src, dest)
        synced.clear()

    def check(step, name):
        if step == "before":
            assert os.stat(w.folder).st_ino in synced
            raise Stop

    w.hub.hook = check
    with mock.patch.object(os, "fsync", sync), mock.patch.object(os, "rename", move):
        assert w.sign(tag, "A", "B") == "stopped"
    w.hub.hook = lambda *args: None
    assert not w.sign(tag, "A", "B") and not w.vault.private


def test_kept(tmp):
    """What is on this computer from the last signing, and when it is used."""
    # A renewal has reached the release API but the public downloads still have yesterday's lists.
    w = World(tmp)
    tag = w.draft("1.2.0", "AB")
    w.out(tag, "A", "B")
    now[0] += 300 * DAY
    web, w.hub.web = w.hub.web, lambda name: b"stale"
    assert "publish " + tag in w.sign(tag, "A", "B") and len(w.vault.private) == 2
    renewed = w.hub.lists(tag)
    now[0] += 8 * DAY
    assert "is out, but" in w.sign(tag, "A", "B") and not w.vault.private and not w.questions
    w.hub.web = web
    assert not w.sign(tag, "A", "B") and not w.vault.private and w.hub.lists(tag) == renewed and len(w.hub.runs) == 1
    # The owner can also finish a renewal with the keyless check. Only matching served lists count.
    now[0] += DAY
    w.hub.web = lambda name: b"stale"
    assert "is out, but" in w.sign(tag, "A", "B")
    done = os.path.join(w.folder, f"{tag}-{int(now[0])}", "done")
    assert "is out, but" in w.publish(tag) and not os.path.exists(done)
    w.hub.web = web
    assert not w.publish(tag) and os.path.exists(done) and not w.questions and len(w.hub.runs) == 1
    now[0] += DAY
    assert not w.sign(tag, "A", "B") and len(w.vault.private) == 2
    # The previous lists are still served if a new upload never started.
    now[0] += DAY
    breaks(w, "before", 1)
    assert w.sign(tag, "A", "B") == "stopped"
    w.hub.hook = lambda *args: None
    assert not w.publish(tag) and not os.path.exists(os.path.join(w.folder, f"{tag}-{int(now[0])}", "done"))
    # A draft that is signed already isn't signed twice.
    w = World(tmp)
    tag = w.draft("1.2.0", "AB")
    assert not w.sign(tag, "A", "B")
    lists = w.hub.lists(tag)
    now[0] += 60
    assert not w.sign(tag, "A", "B") and not w.vault.private and w.hub.lists(tag) == lists and "already" in w.said
    # Somebody deletes one. The kept one goes back.
    w.hub.put(tag, NEW, None)
    assert "has no glide-update-2.txt" in w.publish(tag)
    assert not w.sign(tag, "A", "B") and not w.vault.private and w.hub.lists(tag) == lists
    # Signing approved these files. A rebuild needs a different version.
    w.hub.put(tag, "Glide-1.2.0-windows-x64.zip", windows_zip("1.2.0", key_file("A", "B") + b"# again\n"))
    w.hub.attested.add((hashlib.sha256(w.hub.get(tag, "Glide-1.2.0-windows-x64.zip")).hexdigest(), tag, w.hub.tags[tag]))
    assert "built again" in w.publish(tag) and not w.hub.runs
    now[0] += 60
    assert "new version number" in w.sign(tag, "A", "B") and not w.vault.private and w.hub.lists(tag) == lists
    w.folder = tempfile.mkdtemp(dir=tmp)
    for draft in (True, False):
        w.hub.release(tag)["draft"] = draft
        assert "new version number" in w.sign(tag, "A", "B") and not w.vault.private
    w = World(tmp)
    w.out(w.draft("1.2.0", "AB"), "A", "B")
    # A kept file that was changed isn't uploaded.
    place = max((os.path.join(w.folder, x, "new", OLD) for x in os.listdir(w.folder) if x.startswith("v")))
    up.write(place, b"x")
    w.hub.put(tag, OLD, None)
    now[0] += 60
    assert not w.sign(tag, "A", "B") and len(w.vault.private) == 2 and way(w.hub, "1.1.1") == (["1.1.1", "1.2.0"], "current")
    # One of the kept files is gone.
    os.unlink(place.replace(os.path.basename(os.path.dirname(os.path.dirname(place))), max(x for x in os.listdir(w.folder) if x.startswith("v"))))
    now[0] += 60
    w.hub.put(tag, OLD, None)
    assert not w.sign(tag, "A", "B") and len(w.vault.private) == 2 and "aren't used" in w.said
    # Renewed on another computer: the older list that is kept here never comes back.
    mine, w.folder = w.folder, tempfile.mkdtemp(dir=tmp)
    now[0] += 60
    assert not w.sign(tag, "A", "B")
    theirs, w.folder = w.hub.lists(tag), mine
    w.hub.put(tag, NEW, None)
    now[0] += 60
    assert not w.sign(tag, "A", "B") and len(w.vault.private) == 2 and way(w.hub, "1.2.0") == (["1.2.0"], "current") and w.hub.lists(tag)[OLD] != theirs[OLD]
    # An upload that broke off a long time ago was finished by hand. Months later the same command renews.
    w = World(tmp)
    tag = w.draft("1.2.0", "AB")
    breaks(w, "uploaded", 2)
    assert w.sign(tag, "A", "B") and not (setattr(w.hub, "hook", lambda *a: None) or w.publish(tag))
    now[0] += 90 * DAY
    assert not w.sign(tag, "A", "B") and len(w.vault.private) == 2 and way(w.hub, "1.2.0") == (["1.2.0"], "current")
    # GitHub lets nobody change it. And only the newest release is renewed.
    w.hub.release(tag)["immutable"] = True
    assert "takes a new release" in w.sign(tag, "A", "B") and not w.vault.private
    w.hub.release(tag)["immutable"] = False
    w.out(w.draft("1.3.0", "AB", line=False), "A", "B")
    assert "is newer than v1.2.0" in w.sign(tag, "A", "B") and not w.vault.private


def test_renew_111(tmp):
    """The one pre-switch renewal is tied to the exact public tag, keys, list and downloads."""
    tag, sha = "v1.1.1", up.OLD_READER[1]

    def pinned():
        w = World(tmp)
        w.hub.commits[sha] = w.hub.commits[w.hub.tags[tag]]
        w.hub.tags[tag] = sha
        for a in w.hub.release(tag)["assets"]:
            w.hub.attested.add((a["digest"][7:], tag, sha))
        return w

    def renew(w, names="AB", **how):
        w.vault = Vault(*names)
        return w.do(up.renew_111, store=lambda: up.OnePassword(ask=w.vault), **how)

    w = pinned()
    before = w.hub.web(OLD)
    assert not (why := renew(w)), why
    after = w.hub.web(OLD)
    assert set(w.hub.lists(tag)) == {OLD} and before != after and not w.hub.runs
    assert w.vault.private == [("ed25519", "A")]
    verify = up.openssl_verify(up.read_keys(BARE_FILE))
    assert up.open_list(after, verify)["key"] == "current"
    assert up.open_list(after, verify)["number"] == int(now[0])
    assert way(w.hub, "1.1.1") == (["1.1.1"], "current")
    assert "complete" in w.sign(tag, "A", "B") and "complete" in w.publish(tag)
    stops = {
        "moved tag": lambda w: w.hub.tags.update({tag: "1" * 40}),
        "other keys": lambda w: w.hub.commits[sha].update({up.KEYS: BARE_FILE.replace(b64(PUB["B"]).encode(), b64(PUB["C"]).encode())}),
        "a draft": lambda w: w.hub.release(tag).update(draft=True),
        "immutable": lambda w: w.hub.release(tag).update(immutable=True),
        "N is out": lambda w: w.hub.build("1.2.0", key_file("A", "B"), w.record, draft=False),
        "missing list": lambda w: w.hub.put(tag, OLD, None),
        "damaged list": lambda w: w.hub.put(tag, OLD, b"broken"),
        "spare": lambda w: w.published("1.1.1", "B", now[0] - DAY),
        "future": lambda w: w.published("1.1.1", "A", now[0] + DAY),
        "different public file": lambda w: setattr(w.hub, "web", lambda _: b"different"),
    }
    for why, spoil in stops.items():
        w = pinned()
        spoil(w)
        before = w.hub.lists(tag)
        assert renew(w) and not w.vault.private and w.hub.lists(tag) == before, why
    for system, build in (("windows-x64", windows_zip), ("macos-universal", mac_zip)):
        w = pinned()
        data = build("1.1.1", BARE_FILE + b"# rebuilt\n")
        w.hub.put(tag, f"Glide-1.1.1-{system}.zip", data)
        w.hub.attested.add((hashlib.sha256(data).hexdigest(), tag, sha))
        before = w.hub.lists(tag)
        assert "Do not renew" in renew(w) and not w.vault.private and w.hub.lists(tag) == before
    w = pinned()
    assert "not yours" in renew(w, "AC") and not w.vault.private
    assert "not signed" in renew(w, typed=["no"]) and not w.vault.private


def test_interrupted_draft(tmp):
    """Each surviving signed list constrains a second computer. An unusable local copy needs repair."""
    for left in (OLD, NEW):
        w = World(tmp)
        tag = w.draft("1.2.0", "AB")
        assert not w.sign(tag, "A", "B")
        w.hub.put(tag, NEW if left == OLD else OLD, None)
        before = w.hub.lists(tag)
        data = windows_zip("1.2.0", key_file("A", "B") + b"# rebuilt\n")
        w.hub.put(tag, "Glide-1.2.0-windows-x64.zip", data)
        w.hub.attested.add((hashlib.sha256(data).hexdigest(), tag, w.hub.tags[tag]))
        w.folder = tempfile.mkdtemp(dir=tmp)
        why = w.sign(tag, "A", "B")
        assert left in why and "new version number" in why and not w.vault.private and not w.questions, why
        assert w.hub.lists(tag) == before
    # The two oldest names are carried forward unchanged. Only the middle
    # generation still has a signature on the rebuilt release.
    w = World(tmp)
    w.out(w.draft("1.2.0", "AB"), "A", "B")
    w.out(w.draft("1.3.0", "BC"), "B", "C")
    tag = w.draft("1.4.0", "CD")
    now[0] += 3600
    assert not w.sign(tag, "C", "D")
    w.hub.put(tag, "glide-update-4.txt", None)
    before = w.hub.lists(tag)
    data = windows_zip("1.4.0", key_file("C", "D") + b"# rebuilt\n")
    w.hub.put(tag, "Glide-1.4.0-windows-x64.zip", data)
    w.hub.attested.add((hashlib.sha256(data).hexdigest(), tag, w.hub.tags[tag]))
    w.folder = tempfile.mkdtemp(dir=tmp)
    why = w.sign(tag, "C", "D")
    assert "glide-update-3.txt" in why and "new version number" in why, why
    assert not w.vault.private and not w.questions and w.hub.lists(tag) == before

    for case in ("missing", "damaged", "old", "future"):
        w = World(tmp)
        tag = w.draft("1.2.0", "AB")
        assert not w.sign(tag, "A", "B")
        before = w.hub.lists(tag)
        saved = os.path.join(w.folder, f"{tag}-{int(now[0])}", "new", NEW)
        if case == "missing":
            os.unlink(saved)
        elif case == "damaged":
            up.write(saved, b"broken")
        else:
            now[0] += up.MAX_AGE + DAY if case == "old" else -up.MAX_AHEAD - DAY
        why = w.sign(tag, "A", "B")
        assert "cannot reuse" in why and "restore" in why and "new version number" not in why, (case, why)
        assert not w.vault.private and not w.questions and w.hub.lists(tag) == before


def test_publish(tmp):
    """`publish` stops if any one thing in the draft isn't right, before it starts a check. And after the check, if one byte has changed."""
    w = World(tmp)
    tag = w.draft("1.2.0", "AB")
    assert "has no glide-update.txt and no glide-update-2.txt" in w.publish(tag)
    assert not w.sign(tag, "A", "B")
    good, hub = w.hub.lists(tag), w.hub
    payload = good[OLD].split(b"\n", 1)[1]
    state = lambda: json.dumps([hub.releases, hub.tags, sorted(hub.off_main)])
    was, files, number = state(), dict(hub.commits[hub.tags[tag]]), json.loads(payload)["number"]

    def back():
        hub.releases, hub.tags, off = json.loads(was)
        hub.off_main, hub.runs, hub.conclusion, hub.hook = set(off), [], "success", lambda *a: None
        hub.commits[hub.tags[tag]].clear()
        hub.commits[hub.tags[tag]].update(files)

    def put(old, new):
        return lambda: (hub.put(tag, OLD, old), hub.put(tag, NEW, new))

    def changed(f, ed="A", ml=None):
        """Signed properly, but it says something wrong."""
        o = json.loads(payload)
        f(o)
        return put(*signed((json.dumps(o, ensure_ascii=False, indent=1) + "\n").encode(), ed, ml))
    mac, windows = f"Glide-1.2.0-macos-universal.zip", f"Glide-1.2.0-windows-x64.zip"

    def other_file(name, built):
        if built:  # a proper one from the workflow, from another run
            data = {mac: mac_zip, windows: windows_zip}[name]("1.2.0", key_file("A", "B") + b"# again\n")
            hub.attested.add((hashlib.sha256(data).hexdigest(), tag, hub.tags[tag]))
        else:  # with the same size
            data = hub.get(tag, name)
            i = data.index(b"glide_update as up")
            data = data[:i] + b"G" + data[i + 1:]
        hub.put(tag, name, data)

    def move():
        hub.tags[tag] = "ef" * 20
        hub.commits["ef" * 20] = files

    def newer():
        hub.build("1.2.1", BARE_FILE, w.record.splitlines(True)[1], draft=False)
        w.published("1.2.1", "A", now[0])
    flip = lambda data, i: data[:i] + bytes([data[i] ^ 1]) + data[i + 1:]
    later = signed(payload.replace(b'"number": %d' % number, b'"number": %d' % (number + 1)), "A")
    stops = {
        "no old list": lambda: hub.put(tag, OLD, None), "no new list": lambda: hub.put(tag, NEW, None), "the old list under both names": put(good[OLD], good[OLD]), "the new list under both names": put(good[NEW], good[NEW]),
        "one bit of the old list": put(flip(good[OLD], 200), good[NEW]), "one bit of the first signature": put(good[OLD], flip(good[NEW], 99)), "one bit inside the new list": put(good[OLD], flip(good[NEW], 5000)),
        "two lists, both right, from two signings": put(later[0], good[NEW]), "the other way round": put(good[OLD], later[1]),
        "the partner of the spare": put(good[OLD], signed(payload, "A", "B")[1]), "signed by the spare": put(*signed(payload, "B")), "by an unknown pair": put(*signed(payload, "C")),
        "another version": changed(lambda o: o.update(version="1.2.1")), "from the future": changed(lambda o: o.update(number=int(now[0]) + 3 * DAY)), "older than the last one": changed(lambda o: o.update(number=int(now[0]) - 101 * DAY)),
        "too old": changed(lambda o: o.update(number=int(now[0]) - 400 * DAY)), "other notes": changed(lambda o: o["notes"][0].update(text="Something else.")),
        "another size": changed(lambda o: o["files"][0].update(size=1)), "another hash": changed(lambda o: o["files"][1].update(sha256="ab" * 32)), "nothing for Windows": changed(lambda o: o["files"].pop()),
        "another file in the Windows one": changed(lambda o: o["files"][1]["contents"][0].update(sha256="ab" * 32)), "one more in it": changed(lambda o: o["files"][1]["contents"].append(dict(name="x.dll", size=1, sha256="ab" * 32))),
        "one less in it": changed(lambda o: o["files"][1]["contents"].pop()),
        "another Mac file": lambda: other_file(mac, False), "another Windows file": lambda: other_file(windows, False), "another Mac file that was built": lambda: other_file(mac, True), "another Windows file that was built": lambda: other_file(windows, True),
        "no Mac file": lambda: hub.put(tag, mac, None), "a half Windows file": lambda: hub.put(tag, windows, hub.get(tag, windows), "starter"),
        "the tag moved": move, "not on main any more": lambda: hub.off_main.add(hub.tags[tag]), "two drafts": lambda: hub.releases.append({**hub.release(tag), "id": 7}), "no draft": lambda: hub.releases.remove(hub.release(tag)),
        "a newer version is out": newer, "a pre-release": lambda: hub.release(tag).update(prerelease=True), "one list more": lambda: hub.put(tag, "glide-update-3.txt", good[NEW]),
        "another proof": lambda: hub.commits[hub.tags[tag]].update({up.PROOF: PROOFS["BC"]}), "other keys": lambda: hub.commits[hub.tags[tag]].update({up.KEYS: key_file("A", "B2")})}
    for why, spoil in stops.items():
        back()
        spoil()
        assert w.publish(tag).startswith("error") and not hub.runs and not w.questions and all(r["draft"] for r in hub.releases if r["tag_name"] == tag), (why, w.said)
    back()
    assert "not published" == w.publish(tag, typed=["yes"]) and hub.release(tag)["draft"] and len(hub.runs) == 1
    assert "not published" == w.publish(tag, typed=["yes"]) and len(hub.runs) == 1, "the same files aren't tried twice"
    total = hub.runs[0]["display_title"].split()[-1]

    # Something changes while the question is open. Most of it isn't even noticed by the look at the lists.
    def same_again(name):
        hub.put(tag, name, hub.get(tag, name))
    byte = {f"{'the last' if at else 'the first'} byte of {name}": lambda name=name, at=at: hub.put(tag, name, flip(hub.get(tag, name), at)) for name in (OLD, NEW, mac, windows) for at in (0, -1)}
    for why, spoil in {**stops, **byte, "a new pair of lists": put(*later), "the same file, put there again": lambda: same_again("SHA256SUMS"), "another file, not one of the four": lambda: hub.put(tag, "Glide-1.2.0-linux-x64.deb", b"x")}.items():
        back()
        hub.run(tag, total, status="completed", conclusion="success")
        real = w.do

        def ask_then(question):
            spoil()
            return "1.2.0"
        w.do = lambda f, *a, **how: real(lambda *b, confirm, **more: f(*b, confirm=ask_then, **more), *a, **how)
        try:
            why_not = w.publish(tag)
        finally:
            w.do = real
        assert why_not.startswith("error") and not any(a[:3] == ("api", "--method", "PATCH") for a in hub.asked) and all(r["draft"] for r in hub.releases if r["tag_name"] == tag), (why, why_not)
    # GitHub gives other lists under the same number, and nothing that it says about them has changed.
    back()
    for a in hub.release(tag)["assets"]:
        a["digest"] = None
    hub.run(tag, total, status="completed", conclusion="success")
    ids = {a["name"]: a["id"] for a in hub.release(tag)["assets"]}
    lists = [0]

    def others(what, a):
        lists[0] += what == "ask" and a[0] == "api" and a[1].endswith("/releases?per_page=100")
        if lists[0] == 2:
            hub.bytes[ids[OLD]], hub.bytes[ids[NEW]] = later
    hub.hook = others
    assert "changed since the check" in w.publish(tag) and hub.release(tag)["draft"]
    hub.bytes[ids[OLD]], hub.bytes[ids[NEW]] = good[OLD], good[NEW]
    # The number of the files is another one for every byte in the four, and for another commit or an older release.
    with tempfile.TemporaryDirectory() as d:
        def number_of(sha="a", newest="1.1.1", **other):
            data = {name: other.get(name, hub.get(tag, name)) for name in (OLD, NEW, mac, windows)}
            for name in (mac, windows):
                up.write(os.path.join(d, name), data[name])
            return up.Release.sum(types.SimpleNamespace(t=types.SimpleNamespace(tag=tag, version="1.2.0", sha=sha), newest=newest, directory=d), {name: data[name] for name in (OLD, NEW)})
        back()
        numbers = [number_of(), number_of("b"), number_of(newest="1.1.2")] + [number_of(**{name: flip(hub.get(tag, name), at)}) for name in (OLD, NEW, mac, windows) for at in (0, -1)]
        assert len(set(numbers)) == 11 and number_of() == numbers[0]
    # At the last moment, after the second look at the files.
    back()
    looks = [0]

    def last(what, a):
        if what == "ask" and a[0] == "api" and a[1].endswith("/releases?per_page=100"):
            looks[0] += 1
            if looks[0] == 3:
                same_again(windows)
    hub.hook = last
    assert "changed since the check" in w.publish(tag) and hub.release(tag)["draft"]

    # Only a run of this workflow, for this tag and commit and exactly these files, that went well.
    def tried(**other):
        back()
        hub.conclusion = "failure"  # what a run that is started now comes to
        hub.run(tag, total, **{"status": "completed", "conclusion": "success", **other})
        return w.publish(tag)
    assert not tried()
    runs = {"another workflow": dict(path=".github/workflows/ci.yml"), "another file of that name": dict(path=f".github/workflows/x/{up.CHECKER}"), "another event": dict(event="push"), "another branch": dict(head_branch="main"), "another repository": dict(repository={"full_name": "x/glide"}),
            "other files": dict(display_title=f"Update check {tag} {'0' * 64}"), "another tag": dict(display_title=f"Update check v1.2.1 {total}"), "it failed": dict(conclusion="failure"), "it was skipped": dict(conclusion="skipped"), "it was cancelled": dict(conclusion="cancelled"),
            "a title with more": dict(display_title=f"Update check {tag} {total} x")}
    for why, other in runs.items():
        assert "check of the finished programs failed" in tried(**other) and hub.release(tag)["draft"] and len(hub.runs) == 2, why
    back()
    hub.run("v1.2.0", total, head_sha="cd" * 20, status="completed", conclusion="success")
    hub.conclusion = "failure"
    assert "failed" in w.publish(tag), "another commit"
    # It is running already: nobody starts another one. And one that never ends isn't waited for forever.
    back()
    hub.run(tag, total)
    assert not w.publish(tag) and len(hub.runs) == 1
    back()
    hub.conclusion = None
    hub.hook = lambda what, a: [x.update(status="queued") for x in hub.runs]
    assert "isn't over yet" in w.publish(tag) and len(hub.runs) == 1

    # A timeout before or after the write, including failure of the follow-up read.
    for accepted, readable in ((False, True), (True, True), (True, False)):
        back()
        patches = []

        def timeout(what, args):
            if what == "ask" and args[:3] == ("api", "--method", "PATCH"):
                patches.append(args)
                hub.release(tag)["draft"] = not accepted
                raise SystemExit("lost reply")
            if patches and not readable:
                raise SystemExit("offline")
        hub.hook = timeout
        why = w.publish(tag)
        assert len(patches) == 1 and "Signed-in readers" in w.said
        if not readable:
            assert "may have published" in why
        elif accepted:
            assert not why and "is out." in w.said and w.said.count("is the one in") == 2
        else:
            assert "as a draft" in why
    # Afterwards: what everybody gets. And once more for a release that is out.
    back()
    web, hub.web = hub.web, lambda name: b"x"
    assert "is out, but" in w.publish(tag) and not hub.release(tag)["draft"]
    hub.web = web
    assert not w.publish(tag) and "out already" in w.said and w.said.count("is the one in") == 2
    return len(stops), len(byte), len(runs)


def test_key_changes(tmp):
    """Two key changes. Every name in the record gets the right list, and copies from every version arrive."""
    w = World(tmp)
    w.out(w.draft("1.2.0", "AB"), "A", "B")
    n = w.hub.lists("v1.2.0")
    w.out(w.draft("1.3.0", "BC"), "B", "C")
    assert "Glide" not in "".join(w.questions)
    first = w.hub.lists("v1.3.0")
    assert sorted(first) == [NEW, "glide-update-3.txt", OLD] and first[NEW] == first["glide-update-3.txt"] != n[NEW] and first[NEW][up.ML_LINE:] == first[OLD]
    w.out(w.draft("1.3.1", "BC", line=False), "B", "C")
    first = w.hub.lists("v1.3.1")
    tag = w.draft("1.4.0", "CD")
    now[0] += 3600
    assert not w.sign(tag, "C", "D"), w.said
    assert "Glide 1.0.0 and later, before 1.2.0 (glide-update.txt): after 1.3.1" in w.said and "Glide 1.2.0 and later, before 1.3.0 (glide-update-2.txt): after 1.3.1" in w.said and "NEVER" not in w.said and len(w.questions) == 1
    assert not w.publish(tag), w.said
    second = w.hub.lists(tag)
    assert sorted(second) == [NEW, "glide-update-3.txt", "glide-update-4.txt", OLD] and second[OLD] == first[OLD] and second[NEW] == first[NEW] != second["glide-update-3.txt"] == second["glide-update-4.txt"]
    for when in (0, 300 * DAY):
        assert way(w.hub, "1.1.1", when) == (["1.1.1", "1.3.1", "1.4.0"], "current") and way(w.hub, "1.2.0", when) == (["1.2.0", "1.3.1", "1.4.0"], "current")
        assert way(w.hub, "1.3.0", when) == (["1.3.0", "1.4.0"], "current") and way(w.hub, "1.4.0", when) == (["1.4.0"], "current")
    # Renewed: the lists that are only carried along stay, byte for byte, and aren't even uploaded.
    now[0] += 370 * DAY
    uploads = []
    w.hub.hook = lambda what, name: what == "before" and uploads.append(name)
    assert not w.sign(tag, "C", "D"), w.said
    third = w.hub.lists(tag)
    assert uploads == ["glide-update-3.txt", "glide-update-4.txt"] and {k: v == second[k] for k, v in third.items()} == {OLD: True, NEW: True, "glide-update-3.txt": False, "glide-update-4.txt": False}
    assert way(w.hub, "1.1.1") == (["1.1.1", "1.3.1", "1.4.0"], "current")
    w.hub.hook = lambda *a: None

    # A carried list is missing, broken or another one, or the older release that it leads to is.
    before = json.dumps(w.hub.releases)
    tag = w.draft("1.4.1", "CD", line=False)
    candidate = w.hub.commits[w.hub.tags[tag]]
    for changed in (w.record.replace("1.2.0", "1.1.2"), w.record.replace("# Test", "# Edited")):
        candidate[up.RECORD] = changed
        assert "changed the record" in w.sign(tag, "C", "D") and not w.vault.private
    candidate[up.RECORD] = w.record
    fresh = json.dumps(w.hub.releases)
    at_131 = w.hub.commits[w.hub.tags["v1.3.1"]]

    def another_partner():
        at_131[up.KEYS] = key_file("B2", "C")
        w.hub.put("v1.4.0", NEW, signed(first[OLD].split(b"\n", 1)[1], "B", "B2")[1])
    for why, spoil in {"missing": lambda: w.hub.put("v1.4.0", NEW, None), "broken": lambda: w.hub.put("v1.4.0", NEW, first[NEW] + b" "), "one that they can't read": lambda: w.hub.put("v1.4.0", OLD, third["glide-update-4.txt"][up.ML_LINE:]),
                       "its second signature is wrong": lambda: w.hub.put("v1.4.0", NEW, first[NEW][:99] + (b"A" if first[NEW][99:100] != b"A" else b"B") + first[NEW][100:]),
                       "a partner that those copies don't have": another_partner, "an old list for the new readers": lambda: w.hub.put("v1.4.0", NEW, first[OLD]),
                       "the older release has no Mac file": lambda: w.hub.put("v1.3.1", "Glide-1.3.1-macos-universal.zip", None), "another Windows file": lambda: w.hub.put("v1.3.1", "Glide-1.3.1-windows-x64.zip", b"x"),
                       "another one of that size": lambda: w.hub.put("v1.3.1", "Glide-1.3.1-windows-x64.zip", bytes(len(w.hub.get("v1.3.1", "Glide-1.3.1-windows-x64.zip"))))}.items():
        w.hub.releases = json.loads(fresh)
        spoil()
        assert "older copies need it" in w.sign(tag, "C", "D") or "as it was. Put it back" in w.said and not w.vault.private, (why, w.said)
        at_131[up.KEYS] = key_file("B", "C")
        assert not w.hub.lists(tag)
    w.hub.releases = json.loads(fresh)
    now[0] += 60
    assert not w.sign(tag, "C", "D"), w.said
    # One that must stay is replaced in the draft, by a list that its readers would even take.
    for name in (OLD, NEW):
        keep = w.hub.get(tag, name)
        w.hub.put(tag, name, n[name])
        assert "must stay as it is" in w.publish(tag)
        w.hub.put(tag, name, keep)
    assert not w.publish(tag), w.said

    # The spare is replaced and moves up later. And a release that starts anew.
    w = World(tmp)
    w.out(w.draft("1.2.0", "AB"), "A", "B")
    w.out(w.draft("1.3.0", "AC"), "A", "C")
    w.out(w.draft("1.4.0", "CD"), "C", "D")
    sets = {**SETS, "1.3.0": (3, "AC")}
    assert all(way(w.hub, v, sets=sets) == ([v, "1.3.0", "1.4.0"], "current") for v in ("1.1.1", "1.2.0"))
    for names, some in (("CD", up.ALL), ("BC", up.SOME)):
        w = World(tmp)
        w.out(w.draft("1.2.0", "AB"), "A", "B")
        if some == up.SOME:
            # B moves up, and then both B and C are lost. A copy with B and C never gets D.
            w.out(w.draft("1.3.0", "BC"), "B", "C")
        PROOFS["DA"] = proof("D", "A")
        tag = w.draft("1.4.0", "CD") if some == up.ALL else None
        if some == up.ALL:
            assert "not signed" == w.sign(tag, "C", "D", typed=["1.4.0", "1.4.0"]) and not w.vault.private and w.said.count("NEVER BY THEMSELVES") == 2
            assert not w.sign(tag, "C", "D") and len(w.questions) == 2 and some in w.questions[0], w.said
            assert "not published" == w.publish(tag, typed=["1.4.0"]) and w.hub.release(tag)["draft"]
            assert not w.publish(tag), w.said
            assert way(w.hub, "1.1.1") == (["1.1.1", "1.2.0"], "newer") or way(w.hub, "1.1.1")[0] == ["1.1.1", "1.2.0"]


def test_programs(tmp):
    """What update-check.yml does: one job hands over, the others start the finished programs."""
    env = mock.patch.dict(vars(up), {"ORIGINAL_KEYS": tuple(zip(ROLES, (e for e, _ in BARE))), "paired_openssl": lambda: PROGRAM})

    def unpack(path, directory, system):
        with zipfile.ZipFile(path) as z:
            z.extractall(directory)
        program = os.path.join(directory, *(["Glide.app", "Contents", "MacOS", "Glide"] if system == "darwin" else ["Glide.exe"]))
        os.chmod(program, 0o755)
        return program

    def go(w, tag, total=None, commit=None, spoil=lambda d: None, systems=("linux", "darwin", "win32")):
        d, said = tempfile.mkdtemp(dir=tmp), io.StringIO()
        # Version 1.1.1 and its tool are at the commit that is written down.
        w.hub.commits[up.OLD_READER[1]] = w.hub.commits[w.hub.tags["v1.1.1"]]
        for a in w.hub.release("v1.1.1")["assets"]:
            w.hub.attested.add((a["digest"][7:], "v1.1.1", up.OLD_READER[1]))
        with env, contextlib.redirect_stdout(said), mock.patch.object(time, "time", lambda: now[0]), mock.patch.object(up, "unpack", unpack):
            if total is None:
                with tempfile.TemporaryDirectory() as e:
                    total = up.Release.sum(*up.look(up.Tag(tag, w.hub), e))
            try:
                up.hand_over(tag, commit or w.hub.tags[tag], total, d, w.hub)
                if not os.listdir(os.path.join(d, "before")):
                    os.rmdir(os.path.join(d, "before"))  # as actions/upload-artifact does it
                spoil(d)
                for system in systems:
                    up.programs(d, system)
            except SystemExit as e:
                return str(e), said.getvalue(), d
        return "", said.getvalue(), d
    # The programs above look at the real time.
    now[0] = time.time() - 60
    w = World(tmp)
    # The first with pairs, and the one after it: then the last program is asked too.
    tag = w.draft("1.2.0", "AB")
    assert not w.sign(tag, "A", "B")
    why, said, d = go(w, tag)
    assert not why and said.count("format") == 2 and said.count("before") == 0 and "The reader of 1.1.1, glide-update.txt: newer" in said, (why, said)
    assert sorted(os.listdir(d)) == ["expected.json", "glide_update.py", "lists", "new", "old"]
    clean(*(open(os.path.join(at, n), "rb").read() for at, _, names in os.walk(d) for n in names))
    assert "other files than those" in go(w, tag, total="0" * 64)[0] and "not " + "cd" * 20 in go(w, tag, commit="cd" * 20)[0]
    assert not w.publish(tag)
    now[0] += 5
    following = w.draft("1.2.1", "AB", line=False)
    assert not w.sign(following, "A", "B")
    why, said, _ = go(w, following)
    assert not why and said.count("before Glide.exe, glide-update-2.txt: newer") == 1 and said.count("before Glide, glide-update-2.txt: newer") == 1, (why, said)

    # A finished program with other keys than those at the tag: the build, the attestation and the lists are right.
    for why, inside in {"the old keys": BARE_FILE, "another spare": key_file("A", "C"), "another partner for the spare": key_file("A", "B2"), "the other order": key_file("B", "A")}.items():
        for system, zipped in (("darwin", lambda: mac_zip("1.3.0", key_file("A", "B"), inside)), ("win32", lambda: windows_zip("1.3.0", inside))):
            x = World(tmp)
            tag = x.draft("1.3.0", "AB")
            name = f"Glide-1.3.0-{'macos-universal' if system == 'darwin' else 'windows-x64'}.zip"
            x.hub.put(tag, name, zipped())
            x.hub.attested.add((hashlib.sha256(x.hub.get(tag, name)).hexdigest(), tag, x.hub.tags[tag]))
            assert not x.sign(tag, "A", "B")
            assert "It should say" in go(x, tag, systems=(system,))[0], why

    # Each answer that isn't exactly the one that is expected.
    def expected(f):
        def spoil(d):
            path = os.path.join(d, "expected.json")
            with open(path) as g:
                o = json.load(g)
            f(o)
            up.write(path, json.dumps(o).encode())
        return spoil
    lists = lambda d, name: os.path.join(d, "lists", name)
    for why, spoil in {"the new list is broken": lambda d: up.write(lists(d, NEW), b"x"), "the old list is broken": lambda d: up.write(lists(d, OLD), b"x"), "it takes the old list": lambda d: os.replace(lists(d, NEW), lists(d, OLD)),
                       "another version": expected(lambda o: o["runs"][1][2].update(version="1.2.2")), "another signer": expected(lambda o: o["runs"][1][2].update(signer="x")), "the last version doesn't take it": expected(lambda o: o["runs"][3][2].update(result="current"))}.items():
        assert go(w, following, spoil=spoil)[0], why
    for body, words in (("print('::error::x')", "'::error::x\\n'"), ("print('{}')", "says {}"), ("import sys; print(open(sys.argv[0] + '.json').read()); sys.exit(1)", "ends with 1")):
        d = tempfile.mkdtemp(dir=tmp)
        path = os.path.join(d, "Glide")
        up.write(path, f"#!{sys.executable}\n{body}\n".encode())
        up.write(path + ".json", b'{"file": "x"}')
        os.chmod(path, 0o755)
        try:
            up.try_program(path, None, {"file": "x"})
            raise AssertionError(body)
        except SystemExit as e:
            assert words in str(e) and "\n" not in str(e), e
    # Unpacking for real: nothing with a path in it on Windows.
    d = tempfile.mkdtemp(dir=tmp)
    for name, good in (("Glide.exe", True), ("../Glide.exe", False), ("a/b", False)):
        with zipfile.ZipFile(os.path.join(d, "x.zip"), "w") as z:
            z.writestr(name, "x")
        try:
            assert os.path.isfile(up.unpack(os.path.join(d, "x.zip"), os.path.join(d, "out"), "win32")) and good
        except SystemExit:
            assert not good


def test_format(tmp):
    """Every part of the JSON has to be readable, even where this release ignores the value."""
    raw = World(tmp).hub.get("v1.1.1", OLD).split(b"\n", 1)[1]
    assert up.parse(raw)["version"] == "1.1.1"
    bad = [raw.replace(b'{', b'{"number":1,', 1),
           raw.replace(b'{', br'{"extra":{"x":1,"\u0078":2},', 1),
           raw.replace(b'"text": "', br'"text": "\ud800', 1)]
    for value in (b"NaN", b"Infinity", b"-Infinity", b"1e999", br'"\udfff"', b"[" * 300 + b"]" * 300, b"[" * 2000 + b"]" * 2000):
        bad.append(b'{"extra":' + value + b',' + raw[1:])
    for value in ("no", [{}], [{"name": "a", "size": "5", "sha256": "a" * 64}]):
        obj = json.loads(raw)
        obj["files"][0]["contents"] = value
        bad.append(json.dumps(obj).encode())
    for payload in bad:
        try:
            up.parse(payload)
        except up.Refused as e:
            assert str(e) == "format"
        else:
            raise AssertionError(payload[:120])
    return len(bad)


TESTS = {f.__name__: f for f in (test_format, test_shipped_keys, test_incomplete_pairs, test_release, test_other_ways, test_breaking_off, test_breaking_off_a_renewal, test_sync, test_kept, test_renew_111, test_interrupted_draft, test_publish, test_key_changes, test_programs)}


def main():
    if not sys.argv[1:]:  # each in a process of its own: they patch the clock and the folder for temporary files
        with concurrent.futures.ThreadPoolExecutor(min(4, os.cpu_count() or 1)) as pool:
            done = list(pool.map(lambda name: started([sys.executable, "-B", os.path.abspath(__file__), name]).returncode, TESTS))
        sys.exit(any(done))
    for name in sys.argv[1:]:
        with tempfile.TemporaryDirectory() as root, mock.patch.dict(os.environ, TMPDIR=root):
            with tempfile.TemporaryDirectory(dir=root) as tmp, mock.patch.object(tempfile, "tempdir", tmp):
                os.environ["PROGRAM_CACHE"] = os.path.join(tmp, "cache")
                start = now[0] = time.time()
                result = TESTS[name](tmp)
            assert not os.listdir(root), f"{name} left temporary files behind"
            print(f"{name}: {result or ''} OK ({time.time() - start:.0f} s)", flush=True)


if __name__ == "__main__":
    main()
