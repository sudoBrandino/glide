#!/usr/bin/env python3
"""Reference for formatted text on the clipboard (docs/PROTOCOL.md §5.1): the messages, and what of an HTML
fragment or an RTF document goes across.

  python3 tools/glide_clipboard.py --vectors OUT     write docs/clipboard-vectors.json
  python3 tools/glide_clipboard.py --selftest
  python3 tools/glide_clipboard.py --clean html|rtf < IN

The cleaning never passes markup through. It takes it apart and writes anew what it knows.
Written from the text of the protocol, independently of the Rust and Swift code.
"""
import json, re, struct, sys

TEXT, PNG, PRIVACY, HTML, RTF = 1, 2, 3, 4, 5
CAPS_TEXT, CAPS_PNG, CAPS_PRIVACY, CAPS_SWITCH, CAPS_HTML, CAPS_RTF = 1, 2, 4, 8, 16, 32
CLIPBOARD_MAX = 16 << 20
FORMATTED_MAX = 4 << 20  # HTML, RTF, and a picture next to text: each, cleaned
WS = b" \t\n"


def message(seq, items):
    return b"\x50" + struct.pack("<IB", seq, len(items)) + b"".join(struct.pack("<BI", f, len(b)) + b for f, b in items)


def caps(formats):
    return b"\x51" + struct.pack("<II", formats, CLIPBOARD_MAX)


def takes(formats):
    return b"\x53" + struct.pack("<I", formats)


def to_utf8(b):
    """What a program put on the clipboard as HTML: UTF-8, or UTF-16 (it says so, or every other byte is 0)."""
    if b[:3] == b"\xef\xbb\xbf":
        b = b[3:]
    elif b[:2] in (b"\xff\xfe", b"\xfe\xff") or len(b) >= 4 and b[1] == 0 and b[3] == 0:
        b = b[:len(b) // 2 * 2].decode("utf-16-be" if b[:2] == b"\xfe\xff" else "utf-16-le", "replace").removeprefix("\ufeff").encode("utf-8", "replace")
    return b.decode("utf-8", "replace").encode()


# ---------------------------------------------------------------- HTML

DEPTH = 256
# Gone with what is in them.
RAW = "script style title textarea xmp iframe noembed noframes noscript plaintext template object select audio video canvas datalist".split()
VOID = "br hr wbr col".split()
# Their end may be missing, so they don't count as nested.
LOOSE = "p li dt dd tr td th thead tbody tfoot colgroup caption rb rt rp".split()
NESTED = ("a b strong i em u s strike del ins sub sup small big mark code kbd samp var pre tt q cite abbr dfn time "
          "div span h1 h2 h3 h4 h5 h6 ul ol dl blockquote table font center address article section header footer "
          "main nav aside figure figcaption bdi bdo ruby").split()
TAGS = set(VOID + LOOSE + NESTED)
# In the order in which they are written.
ATTRS = "dir lang align valign bgcolor width height border cellpadding cellspacing colspan rowspan span nowrap start value type color face size href".split()
CELL = "valign bgcolor width height colspan rowspan nowrap".split()
OF_TAG = {
    "td": CELL, "th": CELL, "tr": ["valign", "bgcolor", "height"], "thead": ["valign"], "tbody": ["valign"], "tfoot": ["valign"],
    "table": "bgcolor width height border cellpadding cellspacing".split(), "col": ["span", "width", "valign"],
    "colgroup": ["span", "width", "valign"], "ol": ["start", "type"], "ul": ["type"], "li": ["value", "type"],
    "font": ["color", "face", "size"], "a": ["href"], "hr": ["width"],
}
SIDES = ["top", "right", "bottom", "left"]
PROPS = set("""color background background-color font font-family font-size font-style font-weight font-variant text-align
  text-decoration text-decoration-line text-decoration-style text-decoration-color text-indent text-transform vertical-align
  white-space line-height letter-spacing word-spacing direction width height min-width max-width list-style-type table-layout
  border border-color border-style border-width border-collapse border-spacing border-radius padding margin""".split()
            + [f"{p}-{s}" for p in ("border", "padding", "margin") for s in SIDES]
            + [f"border-{s}-{k}" for s in SIDES for k in ("color", "style", "width")])
VALUE = re.compile(rb"[A-Za-z0-9 #%.,+\-'/()!_\x80-\xff]{1,200}")
COLOR = re.compile(rb"#[0-9A-Fa-f]{3,8}|[A-Za-z]{1,20}")
RULES = {
    "dir": rb"(?i:ltr|rtl|auto)", "lang": rb"[A-Za-z0-9-]{1,35}", "align": rb"(?i:left|right|center|justify)",
    "valign": rb"(?i:top|middle|bottom|baseline)", "bgcolor": COLOR.pattern, "color": COLOR.pattern, "width": rb"[0-9]{1,5}%?", "height": rb"[0-9]{1,5}%?",
    "border": rb"[0-9]{1,3}", "cellpadding": rb"[0-9]{1,3}", "cellspacing": rb"[0-9]{1,3}", "colspan": rb"[1-9][0-9]{0,3}",
    "rowspan": rb"[1-9][0-9]{0,3}", "span": rb"[1-9][0-9]{0,3}", "start": rb"-?[0-9]{1,6}", "value": rb"-?[0-9]{1,6}",
    "type": rb"[1aAiI]|(?i:disc|circle|square)", "size": rb"[+-]?[0-9]",
}
LINK = re.compile(rb"(?i:https?://|mailto:)[^\x00-\x20\x7f\"<>`]+")
LINK_MAX = 4096
NAME = re.compile(rb"[A-Za-z0-9_-]+")
SELECTOR = re.compile(rb"([A-Za-z][A-Za-z0-9]*)?(?:\.([A-Za-z0-9_-]+))?")
MAX_KEYS, MAX_SELECTORS, MAX_CLASSES = 2000, 10000, 8


def lower(b):
    return b.lower()  # bytes: ASCII only


def css_value(v):
    """A value that names no address and calls nothing but a color, else None."""
    v = b" ".join(p for p in re.split(rb"[ \t\n]+", v) if p).replace(b'"', b"'")
    if not VALUE.fullmatch(v) or v.count(b"'") % 2:
        return None
    for m in re.finditer(rb"\(", v):
        if lower(re.search(rb"[A-Za-z0-9_\-\x80-\xff]*$", v[:m.start()]).group()) not in (b"rgb", b"rgba", b"hsl", b"hsla"):
            return None
    return v


def put(style, name, value):
    """The last one counts, also against a shorthand before it."""
    style.pop(name, None)
    style[name] = value


def declarations(css):
    style = {}
    for d in css.split(b";"):
        name, colon, value = d.partition(b":")
        name = lower(name.strip(WS)).decode("latin-1")
        if colon and name in PROPS and (v := css_value(value)) is not None:
            put(style, name, v)
    return style


def unquote(v):
    return re.sub(rb"&quot;|&#34;|&#39;|&apos;", lambda m: b'"' if m.group() in (b"&quot;", b"&#34;") else b"'", v)


def style_sheet(css, sheet, budget):
    """Adds the simple rules (`td`, `.name`, `td.name`) of a `<style>`: Excel's tables need them."""
    css = re.sub(rb"/\*.*?(\*/|\Z)", b" ", css.replace(b"<!--", b" ").replace(b"-->", b" "), flags=re.S)
    i = 0
    while (o := css.find(b"{", i)) >= 0:
        names = css[i:o].rsplit(b";", 1)[-1].strip(WS)
        if names.startswith(b"@"):
            depth, i = 1, o + 1
            while depth and i < len(css):
                depth += {0x7B: 1, 0x7D: -1}.get(css[i], 0)
                i += 1
            continue
        c = css.find(b"}", o)
        if c < 0:
            return
        i, style = c + 1, declarations(css[o + 1:c])
        for s in names.split(b",") if style else ():
            if not budget[0]:
                return
            budget[0] -= 1
            m = SELECTOR.fullmatch(s.strip(WS))
            if m and m.group():
                key = (lower(m[1] or b""), m[2] or b"")
                if key in sheet or len(sheet) < MAX_KEYS:
                    have = sheet.setdefault(key, {})
                    for k, v in style.items():
                        put(have, k, v)


def attributes(h, i):
    """From after a tag's name: ({name: value}, the position after `>`), the first of a name. None: it never ends."""
    out, n = {}, len(h)
    while True:
        while i < n and h[i] in b" \t\n/":
            i += 1
        if i >= n:
            return None
        if h[i] == 0x3E:
            return out, i + 1
        s = i
        i += 1
        while i < n and h[i] not in b" \t\n/>=":
            i += 1
        name, value = lower(h[s:i]), b""
        while i < n and h[i] in WS:
            i += 1
        if i < n and h[i] == 0x3D:
            i += 1
            while i < n and h[i] in WS:
                i += 1
            if i < n and h[i] in b"\"'":
                e = h.find(h[i:i + 1], i + 1)
                if e < 0:
                    return None
                value, i = h[i + 1:e], e + 1
            else:
                s = i
                while i < n and h[i] not in b" \t\n>":
                    i += 1
                value = h[s:i]
        out.setdefault(name.decode("latin-1"), value)


def attribute(name, v):
    """What is written for an attribute, or None."""
    if name == "nowrap":
        return b"nowrap"
    v = v.strip(WS)
    if name == "href":
        return v if len(v) <= LINK_MAX and LINK.fullmatch(v) else None
    if name == "face":
        v = css_value(unquote(v))
        return None if v is None or b"(" in v else v
    if not re.fullmatch(RULES[name], v):
        return None
    return lower(v) if name in ("dir", "align", "valign") else v


def clean_html(h, limit=FORMATTED_MAX):
    """HTML (UTF-8) -> the fragment that goes across. None: nothing formatted is left, or it is too large."""
    if len(h) > CLIPBOARD_MAX:
        return None
    h = h.replace(b"\r\n", b"\n").replace(b"\r", b"\n").translate(None, bytes(c for c in range(32) if c not in b"\t\n") + b"\x7f")
    first = max(h.find(b"<!--StartFragment-->"), 0)
    last = h.find(b"<!--EndFragment-->", first)
    last = len(h) if last < 0 else last
    out, i, n = bytearray(), 0, len(h)
    count, depth, tags = {}, 0, False
    sheet, budget = {}, [MAX_SELECTORS]
    while i < n:
        if len(out) > limit:
            return None
        lt = h.find(b"<", i)
        lt = n if lt < 0 else lt
        if lt > i:
            a, b = max(i, first), min(lt, last)
            out += h[a:b].replace(b">", b"&gt;") if a < b else b""
            i = lt
            continue
        c = h[i + 1] if i + 1 < n else 0
        if h.startswith(b"<!--", i):
            e = h.find(b"-->", i + 4)
            i = n if e < 0 else e + 3
        elif c in b"!?" and c or c == 0x2F and not h[i + 2:i + 3].isalpha():
            e = h.find(b">", i)
            i = n if e < 0 else e + 1
        elif c == 0x2F or bytes([c]).isalpha():
            end = c == 0x2F
            s = i + 1 + end
            e = s
            while e < n and h[e] not in b" \t\n/>":
                e += 1
            tag = lower(h[s:e]).decode("latin-1")
            if end:
                e = h.find(b">", e)
                i = n if e < 0 else e + 1
                if count.get(tag):
                    count[tag] -= 1
                    depth -= tag in NESTED
                    out += b"</" + tag.encode() + b">"
                continue
            got = attributes(h, e)
            if got is None:
                break
            attrs, i = got
            if tag in RAW:
                m = re.compile(rb"(?i)</" + tag.encode()).search(h, i)
                if tag == "style":
                    style_sheet(h[i:m.start() if m else n], sheet, budget)
                i = m.start() if m else n
                continue
            if tag not in TAGS or tag in NESTED and depth >= DEPTH:
                continue
            text = b"<" + tag.encode()
            if tag not in ("br", "wbr"):
                mine = ["dir", "lang", "align"] + OF_TAG.get(tag, [])
                for a in ATTRS:
                    if a in mine and a in attrs and (v := attribute(a, attrs[a])) is not None:
                        text += b" " + a.encode() + b'="' + v + b'"'
                if tag == "a" and b' href="' not in text:
                    continue
                style = dict(sheet.get((tag.encode(), b""), {}))
                classes = [x for x in re.split(rb"[ \t\n]+", attrs.get("class", b"")) if NAME.fullmatch(x)][:MAX_CLASSES] if sheet else []
                for more in [s for x in classes for s in (sheet.get((b"", x), {}), sheet.get((tag.encode(), x), {}))] + [declarations(unquote(attrs.get("style", b"")))]:
                    for k, v in more.items():
                        put(style, k, v)
                if style:
                    text += b' style="' + b";".join(k.encode() + b":" + v for k, v in style.items()) + b'"'
            out += text + b">"
            tags = True
            if tag not in VOID:
                count[tag] = count.get(tag, 0) + 1
                depth += tag in NESTED
        else:
            if first <= i < last:
                out += b"&lt;"
            i += 1
    return bytes(out) if tags and len(out) <= limit else None


# ---------------------------------------------------------------- RTF

RTF_DEPTH, MAX_FONTS = 100, 4096
# Gone with the rest of their group, as everything that `\*` marks as optional.
SKIPPED = set("""info pict object stylesheet header headerl headerr headerf footer footerl footerr footerf footnote annotation
  ftnsep ftnsepc ftncn aftnsep aftnsepc aftncn title subject author operator manager company category keywords comment doccomm
  hlinkbase creatim revtim printim buptim nonshppict shp shpinst shprslt shptxt sp sn sv do tc tcn xe rxe txe bkmkstart bkmkend
  private template filetbl revtbl listtable listoverridetable rsidtbl generator xmlnstbl themedata colorschememapping datastore
  latentstyles objdata objclass objname nonesttables fldtype""".split())
WORDS = set("""fonttbl colortbl ansi mac pc pca ansicpg deff deflang deflangfe uc u f fnil froman fswiss fmodern fscript fdecor
  ftech fbidi fcharset fprq cpg red green blue plain b i ul ulnone ulw uld uldb uldash uldashd uldashdd ulth ulwave ulc strike
  striked sub super nosupersub up dn fs cf cb highlight chcbpat caps scaps expnd expndtw kerning lang langfe ltrch rtlch pard par
  line tab tx tqc tqr tqdec ql qc qr qj li ri fi lin rin sa sb sl slmult keep keepn widctlpar nowidctlpar contextualspacing
  ltrpar rtlpar page cbpat brdrt brdrb brdrl brdrr brdrs brdrth brdrsh brdrdb brdrdot brdrdash brdrhair brdrnone brdrnil brdrw
  brdrcf brsp trowd row nestrow cell nestcell cellx intbl itap lastrow irow irowband trgaph trleft trql trqc trqr trrh trhdr
  trkeep trftsWidth trwWidth trautofit trpaddl trpaddr trpaddt trpaddb trpaddfl trpaddfr trpaddft trpaddfb trbrdrt trbrdrl
  trbrdrb trbrdrr trbrdrh trbrdrv clvertalt clvertalc clvertalb clbrdrt clbrdrl clbrdrb clbrdrr clcbpat clwWidth clftsWidth
  clNoWrap clmgf clmrg clvmgf clvmrg clpadl clpadr clpadt clpadb clpadfl clpadfr clpadft clpadfb emdash endash emspace enspace
  qmspace bullet lquote rquote ldblquote rdblquote zwj zwnj zwbo zwnbo ltrmark rtlmark""".split())
LIMITS = {"f": (0, 32767), "deff": (0, 32767), "u": (-32768, 65535), "uc": (0, 100)}
WORD = re.compile(rb"([A-Za-z]+)(-?[0-9]+)?( ?)")
RTF_LINK = re.compile(rb'[ ]*(?i:HYPERLINK)[ ]+"((?i:https?://|mailto:)[^\x00-\x20\x7f-\xff"<>`\\{}]+)"')
INSTRUCTION_MAX = 8192


def instruction(r, i):
    """The text of a field's instruction, from its group's inside. b"" if it is too long, or has binary data: that may
    hold braces, so this would see another end of the group than the caller, and read the rest again and again."""
    out, depth = bytearray(), 1
    while i < len(r):
        c = r[i]
        if c == 0x7B:
            depth += 1
        elif c == 0x7D:
            depth -= 1
            if not depth:
                break
        elif c == 0x5C:
            if m := WORD.match(r, i + 1):
                if m[1] == b"bin":
                    return b""
                i = m.end()
                continue
            i += 1
            if r[i:i + 1] and r[i] in b"\\{}":
                out.append(r[i])
            elif r[i:i + 1] == b"'":
                out.append(0)  # no part of an address that is let through
        elif c not in b"\r\n":
            out.append(c)
        if len(out) > INSTRUCTION_MAX:
            return b""
        i += 1
    return bytes(out)


def clean_rtf(r, limit=FORMATTED_MAX):
    """RTF -> the document that goes across (ASCII). None: not RTF, too deep or too large."""
    if len(r) > CLIPBOARD_MAX or not r.startswith(b"{\\rtf"):
        return None
    out = bytearray(b"{\\rtf1 ")
    m = WORD.match(r, 2)
    if m[1] != b"rtf":
        return None
    # Fonts come each in a group of its own, or one after the other in one group.
    i, fonts, names = m.end(), 0, 0
    # Each open group: skipped, its brace was written, where, in the font table, has a link.
    groups = [dict(skip=False, open=True, at=0, fonts=False, link=False)]

    def skip(g):
        g["skip"] = True
        if g["open"] and len(out) == g["at"] + 1:
            del out[-1]
            g["open"] = False
            return True
        return False

    def close(g):
        if g["open"] and len(out) == g["at"] + 1:
            del out[-1]  # empty
        elif g["open"]:
            out.append(0x7D)

    while i < len(r) and groups:
        if len(out) > limit:
            return None
        c, g = r[i], groups[-1]
        i += 1
        if c == 0x7B:
            if len(groups) >= RTF_DEPTH:
                return None
            fonts += g["fonts"]
            if fonts > MAX_FONTS:
                return None
            groups.append(dict(skip=g["skip"], open=not g["skip"], at=len(out), fonts=g["fonts"], link=False))
            if not g["skip"]:
                out.append(c)
        elif c == 0x7D:
            close(groups.pop())
        elif c != 0x5C:
            if g["skip"] or c in b"\r\n":
                pass
            elif c == 9:
                out += b"\\tab "
            elif c >= 0x80:
                out += b"\\'%02x" % c
            elif 0x20 <= c < 0x7F:
                out.append(c)
        else:
            star = False
            if r[i:i + 1] == b"*":
                star, i = True, i + 1
                while i < len(r) and r[i] in b" \r\n":
                    i += 1
                if r[i:i + 1] != b"\\":
                    skip(g)
                    continue
                i += 1
            m = WORD.match(r, i)
            if m:
                name, i = m[1].decode(), m.end()
                param = int(m[2]) if m[2] and len(m[2].lstrip(b"-")) <= 10 else None
                if name == "bin":
                    i += max(param or 0, 0)
                if g["skip"]:
                    continue
                if name == "fldinst":
                    link = RTF_LINK.match(instruction(r, i))
                    up = groups[-2] if len(groups) > 1 else None
                    if skip(g) and link and len(link[1]) <= LINK_MAX and up["open"] and not up["link"]:
                        up["link"] = True
                        out += b'\\field {\\*\\fldinst {HYPERLINK "' + link[1] + b'"}}'
                elif star and name != "nesttableprops" or name in SKIPPED:
                    skip(g)
                elif star:
                    out += b"\\*\\nesttableprops "
                elif name == "fldrslt":
                    if len(groups) > 1 and groups[-2]["link"]:
                        out += b"\\fldrslt "
                elif name in WORDS:
                    if m[2] and (param is None or not -(1 << 31) < param < 1 << 31):
                        continue
                    low, high = LIMITS.get(name, (None, None))
                    if low is not None and not (param is not None and low <= param <= high):
                        continue
                    g["fonts"] = g["fonts"] or name == "fonttbl"
                    names += g["fonts"] and name == "f"
                    if names > MAX_FONTS:
                        return None
                    out += b"\\" + m[1] + (b"" if param is None else b"%d" % param) + b" "
                continue
            s = r[i:i + 1]
            i += 1
            if star:
                skip(g)
            if g["skip"]:
                continue
            if s == b"'":
                if re.fullmatch(rb"[0-9A-Fa-f]{2}", r[i:i + 2]):
                    out += b"\\'" + lower(r[i:i + 2])
                    i += 2
            elif s and s in b"~-_\\{}":
                out += b"\\" + s
            elif s and s in b"\r\n":
                out += b"\\par "
            elif s == b"\t":
                out += b"\\tab "
    while groups:
        close(groups.pop())
    return bytes(out) if len(out) <= limit else None


# ---------------------------------------------------------------- vectors

EXCEL = """<html xmlns:x="urn:schemas-microsoft-com:office:excel"><head><meta name=Generator content="Microsoft Excel 15">
<style>
<!--table
	{mso-displayed-decimal-separator:"\\.";}
@page
	{margin:.75in .7in;}
@media print { td {color:red;} .xl65 {color:red;} }
td
	{padding:0px; mso-ignore:padding; color:black; font-size:12.0pt; font-family:Calibri, sans-serif; border:none;}
.xl65
	{mso-style-parent:style0; font-weight:700; border:.5pt solid windowtext; background:#FFFF00;}
td.r, th.r {text-align:right}
-->
</style></head><body link="#0563C1">
<table border=0 cellpadding=0 cellspacing=0 width=174 style='border-collapse:collapse;width:130pt'>
<!--StartFragment-->
 <col width=87 span=2 style='width:65pt'>
 <tr height=21 style='height:16.0pt'>
  <td height=21 class=xl65 width=87>Name</td><td class="xl65 r" x:num>1&nbsp;200</td>
 </tr>
<!--EndFragment-->
</table>not copied
</body></html>"""

HTML_CASES = [
    ("a table from Excel", EXCEL),
    ("from Chrome", "<meta charset='utf-8'><span style=\"color: rgb(32, 33, 34); font-family: &quot;Segoe UI&quot;, sans-serif; display: inline !important; float: none;\">Grüße <b>字</b> </span><a href=\"https://example.com/?a=1&amp;b=2\" onclick=\"go()\" target=_blank>link</a>"),
    ("remote and local pictures", "<p>a<img src=https://example.com/seen.gif>b<img src='file:///C:/Users/me/a.png'>c<img src=data:image/png;base64,AAAA></p>"),
    ("a picture in a style", "<p style=\"background:url(https://example.com/x);color:red;background-image:url(x);list-style-type:image-set(x)\">a</p><td background=https://example.com/y>b</td>"),
    ("a picture behind an escape", "<p style='background:u\\72l(x); color: re/**/d; width: expression(alert(1)); height: calc(1px)'>a</p><b style='background:&#117;rl(x)'>c</b>"),
    ("scripts", "<b>a</b><script>if (a<b) x('</b>')</script><SCRIPT src=x></SCRIPT ><i onmouseover=x()>c</i><svg/onload=x()><math><mi>d"),
    ("a script without an end", "<b>a</b><script>rest"),
    ("links", "<a href='javascript:x()'>a</a><a href='java&#115;cript:x()'>b</a><a href=file:///etc/passwd>c</a><a href=' HTTPS://example.com '>d</a><a href=mailto:a@example.com>e</a><a href='https://a b'>f</a><a href='https://a\"b'>g</a><a>h</a><a href=//example.com>i</a>"),
    ("frames, forms, objects", "<div><iframe src=https://example.com>a</iframe><object data=x>b</object><embed src=x><form action=https://example.com><input value=c><button>d</button></form><link rel=stylesheet href=x><base href=x></div>"),
    ("comments", "<b>a<!-- b --><!DOCTYPE c><?d e?><![if !f]>g<![endif]></b><!-- h"),
    ("only what was copied", "<div style='color:red'>before<!--StartFragment--><b>in</b><!--EndFragment-->after</div>after < too"),
    ("the last style counts", "<style>p{border-top:1px solid red;border:none;color:red}p{color:blue}.a{color:green}</style><p>1<p class=a>2<p class=a style='color:gray;color:url(x)'>3"),
    ("names and ids", "<p id=docs-internal-guid-1 class=secret data-x=1 title=t name=n>a</p>"),
    ("attributes", "<table WIDTH='100%' border=999999 bgcolor=#ff0><tr valign=TOP><td colspan=0 rowspan=02 nowrap colspan=3 width=1e9>a<td align=\"center\" bgcolor='red;' height= 5 >b</table><ol start=-3 type=a><li value=x type=DISC>c</ol><font size=+1 face='&quot;Arial&quot;,sans-serif' color=\"#12g\">d</font>"),
    ("ends without a start", "</b><i>a</b></i></i></p>"),
    ("less and more", "<b>1 < 2 > 1 &lt;script&gt; & &amp; <3 <></b></ >c</"),
    ("tags that never end", "<b>a</b><i title='"),
    ("unknown tags", "<html><body><o:p>a</o:p><blink>b</blink><button>c</button><b/>d"),
    ("line ends and control characters", "<b>a\r\nb\rc\x00\x01<\x02i>d\x7f</b>"),
    ("only text", "just text"),
    ("nothing", ""),
    ("only a picture", "<img src=x>"),
    ("deep", "<div>" * 300 + "a" + "</div>" * 300),
    ("quotes in styles", "<b style='font-family:\"a;b\";color:red'>a</b><b style='font-family:it&#39;s'>b</b><b style=\"font-family:'a',&quot;b&quot;\">c</b>"),
    ("very long values", "<b style='font-family:" + "a" * 201 + ";color:red'>a</b><a href='https://" + "a" * 4090 + "'>b</a>"),
]
MAC_RTF = r"""{\rtf1\ansi\ansicpg1252\cocoartf2761
\cocoatextscaling0\cocoaplatform0{\fonttbl\f0\fswiss\fcharset0 Helvetica-Bold;\f1\fnil Menlo {\*\falt x};}
{\colortbl;\red255\green255\blue255;\red251\green2\blue7;}
{\*\expandedcolortbl;;\cssrgb\c100000\c14913\c0;}
{\info{\author Somebody}{\*\company Their company}}
\pard\tx560\pardirnatural\partightenfactor0

\f0\b\fs24 \cf2 Gr\'fc\'DFe \uc0\u23383 \
{\field{\*\fldinst{HYPERLINK "https://example.com/?a=1&b=2"}}{\fldrslt \cf0 link}}\~x\
}rest"""
RTF_CASES = [
    ("binary data in a field", '{\\rtf1 a{\\field{\\*\\fldinst \\bin1 {HYPERLINK "https://example.com"}{\\fldrslt b}}{\\field{\\*\\fldinst HYPERLINK "https://example.com"\\bin2 }}}{\\fldrslt c}}d}'),
    ("fonts without groups", "{\\rtf1{\\fonttbl\\f0\\fnil A;\\f1\\froman B;}\\f1 a}"),
    ("from TextEdit", MAC_RTF),
    ("not RTF", "plain"),
    ("not RTF either", "{\\rtfx1 a}"),
    ("a file fetched by a field", '{\\rtf1 a{\\field{\\*\\fldinst INCLUDEPICTURE "http://example.com/x" \\\\d}{\\fldrslt b}}c}'),
    ("links", '{\\rtf1{\\field{\\*\\fldinst HYPERLINK "file://x/y"}{\\fldrslt a}}{\\field\\flddirty{\\*\\fldinst { hyperlink  "MAILTO:a@example.com" \\\\l "b"}}{\\fldrslt{\\ul b}}}{\\field{\\fldinst HYPERLINK "https://a\\\'20b"}{\\fldrslt c}}{\\field{\\*\\fldinst HYPERLINK "javascript:x"}{\\fldrslt d}}}'),
    ("objects and pictures", "{\\rtf1 a{\\object\\objemb{\\*\\objdata 0105}{\\result b}}{\\*\\shppict{\\pict\\pngblip 8950}}{\\nonshppict{\\pict 01}}c{\\b d\\pict 0102}e}"),
    ("binary data", "{\\rtf1 a\\bin3 }}}b{\\pict\\bin4 {{{{}c\\bin99999999999 d\\bin-5 e}"),
    ("a template", "{\\rtf1{\\*\\template http://example.com/x}{\\*\\unknown a}\\* b}"),
    ("a star in the middle", "{\\rtf1 {\\b a\\*\\x b}c{\\*}d{\\*\\~ e}f}"),
    ("words that nobody knows", "{\\rtf1\\foo1 a\\B b\\bx0 c\\b0 d\\b-0 e\\b- f}"),
    ("numbers", "{\\rtf1\\f32767 a\\f32768 b\\f-1 c\\f d\\fs2147483647 e\\fs2147483648 f\\fs-99999999999 g\\u-10179 ?\\u65536 h\\li-0012 i}"),
    ("symbols", "{\\rtf1 \\{a\\}\\\\b\\-\\_\\|\\:\\\t\t\\\n\\\r\n\\'e9\\'zz\\'e\xe9\x01\\rquote s}"),
    ("empty groups", "{\\rtf1 {}{{}}{{}a{}}}"),
    ("no end", "{\\rtf1 {\\b a{\\i b"),
    ("an end too early", "{\\rtf1 a}b}c"),
    ("a list", "{\\rtf1{\\*\\listtable{\\list}}{\\listtext\t\\bullet\t}\\ls1\\ilvl0 one\\par}"),
    ("a table", "{\\rtf1\\trowd\\trgaph108\\clbrdrt\\brdrs\\brdrw10\\clcbpat2\\cellx4320\\pard\\intbl a\\cell\\row{\\*\\nesttableprops\\trowd\\cellx9\\nestrow}{\\nonesttables\\par}}"),
    ("99 deep", "{\\rtf1 " + "{a" * 99 + "}" * 100),
    ("100 deep", "{\\rtf1 " + "{a" * 100 + "}" * 101),
    ("too many fonts", "{\\rtf1{\\fonttbl" + "{\\f1 a;}" * 4097 + "}b}"),
]
HTML_PIECES = ["<", ">", "</", "<!--", "-->", "<b", "<b>", "</b>", "<p>", "<td class=a ", "<style>", "</style>", "td{", ".a{", "p.a,b{", "}", "color:red;",
               "border:1px solid;", "font-family:\"x\";", "background:url(x);", "color:rgb(1,2,3)", "&quot;", "&#39;", "'", '"', "=", " ", "\n", "\t", "/", "/>",
               "style=", "style='", 'href="https://a"', "href=", "https://b", "width=5", "align=LEFT", "class=\"a b\"", "<script>", "</script", "<a ", "</a>", "<table>",
               "</table>", "<svg", "<!", "<?", "@media x{", "/*", "*/", ";", ":", ",", "(", ")", "é", "字", "👩‍💻", "a", "B", "1", "&", "\0", "\r", "<!--StartFragment-->",
               "<!--EndFragment-->", "<div>", "</div>", "<br>", "nowrap", "<textarea>", "\\", "dir=rtl", "\x7f", "%", "-", "!important"]
RTF_PIECES = ["{", "}", "\\", "\\*", "\\*\\", "{\\*\\fldinst ", "{\\field", "{\\fldrslt ", "HYPERLINK ", '"https://a"', '"', "\\b", "\\b0 ", "\\bin", "\\bin3 ", "\\f", "\\f1",
              "\\u", "\\u-5 ?", "\\'", "\\'e9", "\\'4", "1", "-", "0", "9999999999", " ", "\n", "\r", "\t", "a", "Z", ";", "{\\fonttbl", "{\\pict", "\\info ", "\\par", "\\x",
              "\\{", "\\}", "\\\\", "\\~", "\xe9", "\0", "\x7f", "{\\*\\nesttableprops", "\\fldinst"]


def generated(pieces, start, n, seed):
    """The same cases on every computer."""
    out = []
    for _ in range(n):
        s, k = start, 0
        while True:
            seed = (seed * 6364136223846793005 + 1442695040888963407) % (1 << 64)
            k = k or 2 + (seed >> 33) % 40
            s += pieces[(seed >> 40) % len(pieces)]
            k -= 1
            if k == 1:
                break
        out.append(s)
    return out


def cleaned(kind, s):
    out = clean_html(s.encode()) if kind == "html" else clean_rtf(s.encode("latin-1"))
    return None if out is None else out.decode()


def vectors(n=300):
    small = b"\x89PNG"
    out = {
        "caps": caps(CAPS_TEXT | CAPS_PNG | CAPS_PRIVACY | CAPS_SWITCH | CAPS_HTML | CAPS_RTF).hex(),
        "takes": takes(CAPS_TEXT | CAPS_PNG | CAPS_HTML | CAPS_RTF).hex(),
        "formatted": message(1, [(TEXT, b"hi"), (PNG, small), (HTML, b"<b>hi</b>"), (RTF, b"{\\rtf1 \\b hi}")]).hex(),
        "utf8": [{"in": a.hex(), "out": to_utf8(a).decode()} for a in
                 [b"<b>\xc3\xa9", b"\xef\xbb\xbf<b>", "\ufeff<b>é字".encode("utf-16-le"), "\ufeff<b>é".encode("utf-16-be"), "<b>é👩".encode("utf-16-le"), b"<b>\xff\xe5\xadx", b"", b"<\0"]],
    }
    for kind, cases, pieces, start in (("html", HTML_CASES, HTML_PIECES, ""), ("rtf", RTF_CASES, RTF_PIECES, "{\\rtf1 ")):
        named = [{"name": name, "in": s, "out": cleaned(kind, s)} for name, s in cases]
        out[kind] = named + [{"in": s, "out": cleaned(kind, s)} for s in generated(pieces, start, n, 27)]
    return out


def selftest():
    bad = 0

    def check(ok, what):
        nonlocal bad
        if not ok:
            bad += 1
            print("FAIL:", what)

    for kind, clean in (("html", clean_html), ("rtf", clean_rtf)):
        pieces, start = (HTML_PIECES, "") if kind == "html" else (RTF_PIECES, "{\\rtf1 ")
        cases = [s for _, s in (HTML_CASES if kind == "html" else RTF_CASES)] + generated(pieces, start, 20000, 1)
        for s in cases:
            b = s.encode("utf-8" if kind == "html" else "latin-1")
            once = clean(b)
            if once is None:
                continue
            check(clean(once) == once, f"cleaning twice changes something: {s!r}")
            if kind == "html":
                check(not re.search(rb"(?i)<(?!/?[a-z][a-z0-9]*[ >])|<[^>]*(?:url|\son|src|&#)|<(?:script|img|style|svg)", once), f"markup got through: {s!r} -> {once!r}")
                check(all(k in TAGS for k in re.findall(r"</?([a-z0-9]+)", once.decode())), f"a tag got through: {s!r}")
                check(once.count(b"<") == once.count(b">"), f"half a tag: {s!r}")
            else:
                check(once.isascii() and all(c >= 0x20 for c in once), f"not plain: {s!r}")
                depth = 0
                for c in re.sub(rb"\\[\\{}]", b"", once):
                    depth += (c == 0x7B) - (c == 0x7D)
                check(depth == 0, f"groups don't match: {s!r} -> {once!r}")
                check(all(w in WORDS | {"rtf", "field", "fldinst", "fldrslt", "nesttableprops"} for w in re.findall(r"\\([A-Za-z]+)", once.decode().replace("\\\\", ""))), f"a word got through: {s!r} -> {once!r}")
    check(clean_html(b"<b>" + b"a" * FORMATTED_MAX) is None and clean_rtf(b"{\\rtf1 " + b"a" * FORMATTED_MAX) is None, "too large")
    print("glide_clipboard selftest:", "FAILED" if bad else "OK")
    return bad == 0


def main():
    a = sys.argv[1:]
    if a[:1] == ["--vectors"] and len(a) == 2:
        with open(a[1], "w", encoding="utf-8", newline="\n") as f:
            json.dump(vectors(), f, indent=1)
            f.write("\n")
    elif a == ["--selftest"]:
        sys.exit(0 if selftest() else 1)
    elif a[:1] == ["--clean"] and a[1:] in (["html"], ["rtf"]):
        b = sys.stdin.buffer.read()
        sys.stdout.buffer.write((clean_html(to_utf8(b)) if a[1] == "html" else clean_rtf(b)) or b"")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
