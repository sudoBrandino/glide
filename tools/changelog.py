#!/usr/bin/env python3
"""Entries for CHANGELOG.md, one file for each pull request (changelog.d/README.md).

  tools/changelog.py check       every file in changelog.d/ can be folded; prints how many there are
  tools/changelog.py fold        puts them under [Unreleased] in CHANGELOG.md and deletes them
  tools/changelog.py --selftest

A file that can't be read as headings and bullets is an error, and then nothing is changed.
"""
import pathlib
import re
import sys
import tempfile

HEADINGS = ["Added", "Changed", "Deprecated", "Removed", "Fixed", "Security"]


class Bad(Exception):
    pass


def parse(text, where):
    """{heading: [entry, ...]}, where an entry is a bullet with its further lines."""
    out, heading = {}, None
    for n, line in enumerate(text.splitlines(), 1):
        line = line.rstrip()
        if line.startswith("#"):
            m = re.fullmatch(r"### (\w+)", line)
            if not m or m[1] not in HEADINGS:
                raise Bad(f"{where}:{n}: '{line}' is not one of the headings: ### {', ### '.join(HEADINGS)}")
            heading = out.setdefault(m[1], [])
        elif line.startswith("- "):
            if heading is None:
                raise Bad(f"{where}:{n}: an entry needs a heading above it, such as '### Added'")
            heading.append([line])
        elif not line:
            if heading:
                heading[-1].append(line)
        elif line.startswith("  ") and heading:
            heading[-1].append(line)
        else:
            raise Bad(f"{where}:{n}: neither a '- ' bullet nor a further line of one, which starts with two spaces")
    return {h: ["\n".join(e).rstrip() for e in es] for h, es in out.items()}


def entry_files(root):
    return sorted(p for p in (root / "changelog.d").glob("*") if p.name != "README.md")


def collect(root):
    """The files and what is in them, in the order of their names."""
    files, new = entry_files(root), {}
    for p in files:
        where = f"changelog.d/{p.name}"
        if p.suffix != ".md" or not p.is_file():
            raise Bad(f"{where}: only .md files belong here")
        got = parse(p.read_text(encoding="utf-8"), where)
        if not any(got.values()):
            raise Bad(f"{where}: no entry in it")
        if any(not es for es in got.values()):
            raise Bad(f"{where}: a heading without an entry")
        for h, es in got.items():
            new.setdefault(h, []).extend(es)
    return files, new


def fold(root):
    files, new = collect(root)
    if not files:
        return 0
    path = root / "CHANGELOG.md"
    text = path.read_text(encoding="utf-8")
    m = re.search(r"^## \[Unreleased\]\n(.*?)(?=^## \[|^\[[^\]\n]+\]: |\Z)", text, re.S | re.M)
    if not m:
        raise Bad("CHANGELOG.md has no '## [Unreleased]' section")
    # What is there already stays first.
    old = parse(m[1], "CHANGELOG.md, [Unreleased]")
    parts = [f"### {h}\n\n" + "\n".join(old.get(h, []) + new.get(h, [])) for h in HEADINGS if old.get(h) or new.get(h)]
    section = "## [Unreleased]\n\n" + "\n\n".join(parts) + "\n\n"
    path.write_text(text[: m.start()] + section + text[m.end():], encoding="utf-8")
    for p in files:
        p.unlink()
    return len(files)


def selftest():
    before = "# Changelog\n\n## [Unreleased]\n\n### Fixed\n\n- Old fix.\n\n## [1.0.0] - 2026-01-01\n\n### Added\n\n- First.\n\n[1.0.0]: https://example.com\n"
    entries = {
        "b.md": "### Added\n\n- B, on\n  two lines.\n\n  And a paragraph.\n",
        "a.md": "### Security\n\n- A sec.\n\n### Added\n- A one.\n- A \u00fc two.\n",
    }

    def tree(changelog, files):
        root = pathlib.Path(tempfile.mkdtemp())
        (root / "changelog.d").mkdir()
        (root / "changelog.d/README.md").write_text("The rule.\n")
        (root / "CHANGELOG.md").write_text(changelog, encoding="utf-8")
        for name, text in files.items():
            (root / "changelog.d" / name).write_text(text, encoding="utf-8")
        return root

    root = tree(before, entries)
    assert fold(root) == 2
    want = ("# Changelog\n\n## [Unreleased]\n\n### Added\n\n- A one.\n- A \u00fc two.\n- B, on\n  two lines.\n\n  And a paragraph.\n\n"
            "### Fixed\n\n- Old fix.\n\n### Security\n\n- A sec.\n\n## [1.0.0] - 2026-01-01\n\n### Added\n\n- First.\n\n[1.0.0]: https://example.com\n")
    got = (root / "CHANGELOG.md").read_text(encoding="utf-8")
    assert got == want, got
    assert [p.name for p in (root / "changelog.d").iterdir()] == ["README.md"]
    assert fold(root) == 0 and (root / "CHANGELOG.md").read_text(encoding="utf-8") == want, "nothing to do changes nothing"
    # An empty section, also as the last one in the file.
    for changelog in ("## [Unreleased]\n\n## [1.0.0]\n", "## [Unreleased]\n", "## [Unreleased]\n[1.0.0]: https://example.com\n"):
        root = tree(changelog, {"a.md": "### Fixed\n\n- X.\n"})
        assert fold(root) == 1
        assert (root / "CHANGELOG.md").read_text() == changelog.replace("## [Unreleased]\n", "## [Unreleased]\n\n### Fixed\n\n- X.\n\n", 1).replace("\n\n\n", "\n\n")
    # Nothing is lost quietly, and nothing half done.
    for name, text in {
        "a.md": "- No heading.\n", "b.md": "### New\n\n- X.\n", "c.md": "### Added\n\nNo bullet.\n", "d.md": "", "e.md": "### Added\n",
        "f.txt": "### Added\n\n- X.\n", "g.md": "## Added\n\n- X.\n", "h.md": "### Added\n\n- X.\n\n### Fixed\n",
    }.items():
        root = tree(before, {"0.md": "### Added\n\n- Good.\n", name: text})
        try:
            fold(root)
        except Bad as e:
            assert name in str(e), e
        else:
            raise AssertionError(f"{name} was taken")
        assert (root / "CHANGELOG.md").read_text(encoding="utf-8") == before and len(entry_files(root)) == 2
    print("changelog: selftest passed")


def main(args):
    root = pathlib.Path(__file__).resolve().parent.parent
    try:
        if args == ["check"]:
            print(len(collect(root)[0]))
        elif args == ["fold"]:
            n = fold(root)
            print(f"CHANGELOG.md: {n} {'file' if n == 1 else 'files'} from changelog.d/ put under [Unreleased]")
        elif args == ["--selftest"]:
            selftest()
        else:
            sys.exit(__doc__)
    except Bad as e:
        sys.exit(f"error: {e}")


if __name__ == "__main__":
    main(sys.argv[1:])
