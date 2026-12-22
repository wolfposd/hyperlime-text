"""Markdown to minihtml, for model output.

Everything from the model is escaped: raw HTML is shown as text, never
markup. Supported: paragraphs, ATX headings, fenced code blocks, bullet and
numbered lists, block quotes (shown as blockquote), horizontal rules, and
inline code, **bold**, *italic*, and links. Only http, https and mailto links
become anchors; other link targets stay plain text.
"""

import html as _html
import re

_FENCE_RE = re.compile(r"^ {0,3}(`{3,}|~{3,})(.*)$")
_HEADING_RE = re.compile(r"^ {0,3}(#{1,6})(?:[ \t]+(.*?))?[ \t]*$")
_HR_RE = re.compile(r"^ {0,3}([-*_])(?:[ \t]*\1){2,}[ \t]*$")
_UL_RE = re.compile(r"^[ \t]*[-*+][ \t]+(.*)$")
_OL_RE = re.compile(r"^[ \t]*\d{1,9}[.)][ \t]+(.*)$")
_QUOTE_RE = re.compile(r"^ {0,3}>[ \t]?(.*)$")

_CODE_SPAN_RE = re.compile(r"(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)", re.S)
_LINK_RE = re.compile(r"\[([^\]\n]+)\]\(([^)\s]+)\)")
_BARE_URL_RE = re.compile(r"https?://[^\s<>\"'\x00]+")
_SAFE_HREF_RE = re.compile(r"^(https?://|mailto:)[^\s\"'<>]+$", re.I)
_BOLD_STAR_RE = re.compile(r"\*\*(?=\S)(.+?)(?<=\S)\*\*")
_BOLD_UNDER_RE = re.compile(r"(?<!\w)__(?=\S)(.+?)(?<=\S)__(?!\w)")
_ITALIC_STAR_RE = re.compile(r"(?<![\w*])\*(?=\S)(.+?)(?<=\S)\*(?![\w*])")
_ITALIC_UNDER_RE = re.compile(r"(?<![\w_])_(?=\S)(.+?)(?<=\S)_(?![\w_])")
_SLOT_RE = re.compile(r"\x00(\d+)\x00")


def esc(text):
    """HTML-escapes ``text`` (quotes too, so it is safe in attributes)."""
    return _html.escape(text, quote=True)


def to_minihtml(text):
    """The minihtml fragment for Markdown ``text``."""
    text = (text or "").replace("\r\n", "\n").replace("\r", "\n").replace("\x00", "")
    return "".join(_blocks(text.split("\n")))


def _blocks(lines):
    out = []
    para = []
    i = 0

    def flush():
        if para:
            out.append("<p>%s</p>" % "<br>".join(inline(line.strip()) for line in para))
            del para[:]

    while i < len(lines):
        line = lines[i]
        stripped = line.strip()
        if not stripped:
            flush()
            i += 1
            continue

        fence = _FENCE_RE.match(line)
        if fence and not (fence.group(1)[0] == "`" and "`" in fence.group(2)):
            flush()
            marker = fence.group(1)
            body = []
            i += 1
            while i < len(lines):
                close = lines[i].strip()
                if close.startswith(marker[0] * len(marker)) and set(close) == {marker[0]} \
                        and len(close) >= len(marker):
                    i += 1
                    break
                body.append(lines[i])
                i += 1
            out.append("<pre><code>%s</code></pre>" % esc("\n".join(body)))
            continue

        heading = _HEADING_RE.match(line)
        if heading:
            flush()
            level = min(len(heading.group(1)), 4)
            title = re.sub(r"(?:^|[ \t]+)#+[ \t]*$", "", (heading.group(2) or "").strip())
            out.append("<h%d>%s</h%d>" % (level, inline(title), level))
            i += 1
            continue

        if _HR_RE.match(line):
            flush()
            out.append('<div class="hr"></div>')
            i += 1
            continue

        if _UL_RE.match(line) or _OL_RE.match(line):
            flush()
            ordered = _OL_RE.match(line) is not None
            items = []
            while i < len(lines):
                cur = lines[i]
                m = (_OL_RE if ordered else _UL_RE).match(cur)
                if m:
                    items.append(m.group(1).strip())
                elif cur.strip() and items and cur[:1] in (" ", "\t"):
                    items[-1] += " " + cur.strip()  # continuation line
                else:
                    break
                i += 1
            tag = "ol" if ordered else "ul"
            out.append("<%s>%s</%s>" % (tag, "".join(
                "<li>%s</li>" % inline(item) for item in items), tag))
            continue

        if _QUOTE_RE.match(line):
            flush()
            inner = []
            while i < len(lines) and _QUOTE_RE.match(lines[i]):
                inner.append(_QUOTE_RE.match(lines[i]).group(1))
                i += 1
            out.append("<blockquote>%s</blockquote>" % "".join(_blocks(inner)))
            continue

        para.append(line)
        i += 1
    flush()
    return out


def inline(text):
    """The minihtml for one run of inline Markdown (no block structure)."""
    slots = []

    def stash(html_text):
        slots.append(html_text)
        return "\x00%d\x00" % (len(slots) - 1)

    def code(m):
        body = m.group(2)
        if len(body) > 2 and body[0] == body[-1] == " " and body.strip():
            body = body[1:-1]
        return stash("<code>%s</code>" % esc(body))

    def link(m):
        label, href = m.group(1), m.group(2)
        if not _SAFE_HREF_RE.match(href):
            return m.group(0)
        return stash('<a href="%s">%s</a>' % (esc(href), esc(label)))

    def bare(m):
        url = m.group(0)
        trimmed = url.rstrip(".,;:!?)")
        if not _SAFE_HREF_RE.match(trimmed):
            return url
        tail = url[len(trimmed):]
        return stash('<a href="%s">%s</a>' % (esc(trimmed), esc(trimmed))) + esc(tail)

    text = _CODE_SPAN_RE.sub(code, text)
    text = _LINK_RE.sub(link, text)
    text = _BARE_URL_RE.sub(bare, text)
    text = esc(text)
    text = _BOLD_STAR_RE.sub(r"<b>\1</b>", text)
    text = _BOLD_UNDER_RE.sub(r"<b>\1</b>", text)
    text = _ITALIC_STAR_RE.sub(r"<i>\1</i>", text)
    text = _ITALIC_UNDER_RE.sub(r"<i>\1</i>", text)
    return _SLOT_RE.sub(lambda m: slots[int(m.group(1))], text)
