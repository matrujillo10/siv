"""Small Markdown-to-HTML renderer for this repository's documents. Standard library only.

It covers the subset the repository uses: ATX headings, fenced code (also inside lists), nested
lists, task items, pipe tables, block quotes, rules, `<details>`/`<img>` HTML and the usual inline
marks. Unknown HTML is escaped, never passed through.
"""
import html
import re

SAFE_TAG = re.compile(r"</?(?:details|summary|br|kbd|sub|sup|img)(?:\s[^<>]*)?/?>", re.I)
FENCE = re.compile(r"^(\s*)(`{3,}|~{3,})\s*([\w+-]*)[^`]*$")
ITEM = re.compile(r"^(\s*)([-*+]|\d+[.)])(\s+)(.*)$")
HEADING = re.compile(r"^(#{1,6})\s+(.*?)\s*#*\s*$")
TABLE_RULE = re.compile(r"^\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*$")

KEYWORDS = {
    "siv": "metamodel enum entity subset relation predicate rule opaque ruleset binder exceptions scenario "
    "summary docs reason invariant allow baseline for when forbid assert exists forall where and or not implies in on of as "
    "use bind import preset override exclude because unclassified except expect via avoiding count acyclic has "
    "true false pass fail warn",
    "python": "from import def return with as class for in if elif else try except raise not and or None True False "
    "lambda while yield assert is pass async await",
    "rust": "fn let mut pub use struct enum impl match if else for in while loop return mod crate self Self true "
    "false const static async await move ref where trait type as dyn",
    "sql": "CREATE TABLE ALTER INDEX POLICY ENABLE FORCE ROW LEVEL SECURITY ON USING PRIMARY KEY REFERENCES NOT NULL "
    "UNIQUE DEFAULT ADD COLUMN CONSTRAINT FOREIGN CHECK FOR TO WITH IF EXISTS DROP SELECT INSERT INTO VALUES",
    "bash": "if then else fi for do done case esac function export",
    "toml": "true false",
    "json": "true false null",
    "yaml": "true false null",
}
COMMENT = {"siv": r"//[^\n]*", "rust": r"//[^\n]*", "sql": r"--[^\n]*", "json": r"(?!)"}


def esc(text):
    return html.escape(text, quote=True)


def slugify(text):
    text = re.sub(r"<[^>]+>", "", text)
    text = html.unescape(text).strip().lower()
    return re.sub(r"[^\w\- ]", "", text).replace(" ", "-")


def highlight(code, lang):
    lang = {"sh": "bash", "zsh": "bash", "py": "python", "rs": "rust", "yml": "yaml", "jsonl": "json"}.get(lang, lang)
    if lang == "diff":
        out = []
        for line in code.split("\n"):
            tag = {"+": "ins", "-": "del"}.get(line[:1])
            out.append(f"<{tag}>{esc(line)}</{tag}>" if tag else esc(line))
        return "\n".join(out)
    if lang not in KEYWORDS:
        return esc(code)
    strings = r'"""[\s\S]*?"""|"(?:\\.|[^"\\\n])*"' + ("" if lang in ("rust", "siv") else r"|'(?:\\.|[^'\\\n])*'")
    comment = COMMENT.get(lang, r"(?<!\S)#[^\n]*")
    words = "|".join(sorted(KEYWORDS[lang].split(), key=len, reverse=True))
    token = re.compile(
        rf"(?P<c>{comment})|(?P<s>{strings})|(?P<k>(?<![\w.$-])(?:{words})(?![\w-]))|(?P<n>(?<![\w.])\d[\d_.]*(?!\w))",
        re.I if lang == "sql" else 0,
    )
    out, pos = [], 0
    for m in token.finditer(code):
        out.append(esc(code[pos : m.start()]))
        out.append(f'<span class="tk-{m.lastgroup}">{esc(m.group())}</span>')
        pos = m.end()
    return "".join(out) + esc(code[pos:])


def code_block(code, lang="", name="Code"):
    label = f' data-lang="{esc(lang)}"' if lang else ""
    return f'<div class="code"{label}><pre tabindex="0" role="group" aria-label="{esc(name)}"><code>{highlight(code, lang)}</code></pre></div>'


def mermaid_map(source, level):
    """The one Mermaid diagram in the docs is a component map: show it as grouped lists, with edges in words."""
    names, groups, edges, current = {}, [], [], None
    for line in map(str.strip, source.splitlines()):
        m = re.match(r'subgraph\s+(\w+)\["(.+)"\]', line)
        if m:
            current = (m[2], [])
            groups.append(current)
        elif line == "end":
            current = None
        elif m := re.match(r'(\w+)\["(.+)"\]$', line):
            names[m[1]] = m[2]
            if current:
                current[1].append(m[1])
            else:
                groups.append((None, [m[1]]))
        elif m := re.match(r"(\w+)\s+(-->|-\.->)\s+(\w+)$", line):
            edges.append(m.groups())
    out = ['<div class="cmap" role="group" aria-label="Component map">']
    for title, members in groups:
        out.append("<section>" + (f"<h{level}>{esc(title)}</h{level}>" if title else "") + "<ul>")
        for node in members:
            to = [names[b] + (" (port)" if kind != "-->" else "") for a, kind, b in edges if a == node]
            uses = f"<span>Uses {esc('; '.join(to))}</span>" if to else ""
            out.append(f"<li><b>{esc(names[node])}</b>{uses}</li>")
        out.append("</ul></section>")
    return "".join(out) + "</div>"


class Markdown:
    def __init__(self, link=lambda url: url, image=lambda url: url, shift=0):
        self.link, self.image, self.shift = link, image, shift
        self.level, self.section, self.named, self.unknown_math = shift, "", {}, []
        self.toc, self.seen = [], {}

    # ---- inline -------------------------------------------------------------------------------
    def inline(self, text):
        kept = []

        def keep(value):
            kept.append(value)
            return f"\x00{len(kept) - 1}\x00"

        text = re.sub(
            r"(?<!`)(`+)(?!`)(.+?)(?<!`)\1(?!`)",
            lambda m: keep(f"<code>{esc(m[2].strip() if m[2].strip() else m[2])}</code>"),
            text,
            flags=re.S,
        )
        text = re.sub(r"\\([\\`*_{}\[\]()#+\-.!|<>$])", lambda m: keep(esc(m[1])), text)
        text = re.sub(r"\$([^$\n]+)\$", lambda m: keep(self.math(m[1])), text)
        text = SAFE_TAG.sub(lambda m: keep(self.tag(m[0])), text)
        text = re.sub(
            r"<(https?://[^>\s]+)>", lambda m: keep(f'<a href="{esc(m[1])}">{esc(m[1])}</a>'), text
        )
        text = html.escape(text, quote=False)
        text = re.sub(
            r"!\[([^\]]*)\]\(([^)\s]+)\)",
            lambda m: keep(f'<img src="{esc(self.image(m[2]))}" alt="{esc(m[1])}" loading="lazy">'),
            text,
        )
        text = re.sub(r"\[((?:[^\[\]]|\[[^\]]*\])+)\]\(([^)\s]+)(?:\s+&quot;.*?&quot;)?\)", self.anchor(keep), text)
        text = re.sub(r"\*\*(?=\S)(.+?)(?<=\S)\*\*", r"<strong>\1</strong>", text, flags=re.S)
        text = re.sub(r"(?<![\w*])\*(?=[^\s*])(.+?)(?<=[^\s*])\*(?![\w*])", r"<em>\1</em>", text, flags=re.S)
        text = re.sub(r"(?<!\w)_(?=[^\s_])(.+?)(?<=[^\s_])_(?!\w)", r"<em>\1</em>", text, flags=re.S)
        while "\x00" in text:
            text = re.sub(r"\x00(\d+)\x00", lambda m: kept[int(m[1])], text)
        return text

    def anchor(self, keep):
        def replace(m):
            url = self.link(html.unescape(m[2]))
            return m[1] if url is None else keep(f'<a href="{esc(url)}">') + m[1] + keep("</a>")

        return replace

    def tag(self, raw):
        if raw.lower().startswith("<img"):
            attrs = dict(re.findall(r'(\w+)="([^"]*)"', raw))
            width = f' width="{esc(attrs["width"])}"' if attrs.get("width", "").isdigit() else ""
            alt = esc(html.unescape(attrs.get("alt", "")))
            return f'<img src="{esc(self.image(attrs.get("src", "")))}" alt="{alt}"{width} loading="lazy">'
        name = re.match(r"</?\w+", raw)[0].lower()
        return name + ">"

    def math(self, source):
        """The few constructs the docs use. Anything else is reported, so raw LaTeX never ships."""
        text = re.sub(r"\\text\{([^{}]*)\}", r"\1", source)
        text = re.sub(r"\\(neq|min)(?![A-Za-z])", lambda m: {"neq": "≠", "min": "min"}[m[1]], text)
        text = re.sub(r"_(?:\{(\w+)\}|(\w))", lambda m: f"<sub>{m[1] or m[2]}</sub>", esc(text))
        if re.search(r"[\\{}^_]", text):
            self.unknown_math.append(source)
        return text

    def name(self, kind):
        """Accessible name for a scrollable block: its kind and section, numbered when repeated."""
        n = self.named[kind, self.section] = self.named.get((kind, self.section), 0) + 1
        return f"{kind}{f' {n}' if n > 1 else ''}" + (f": {self.section}" if self.section else "")

    # ---- blocks -------------------------------------------------------------------------------
    def render(self, text):
        text = re.sub(r"\A---\n.*?\n---\n", "", text, flags=re.S)
        return self.blocks(re.sub(r"<!--.*?-->", "", text, flags=re.S).expandtabs(4).split("\n"))

    def heading(self, level, raw):
        level = self.level = min(level + self.shift, self.level + 1, 6)
        body = self.inline(raw)
        self.section = html.unescape(re.sub(r"<[^>]+>", "", body))
        base = slugify(body)
        n = self.seen.get(base, 0)
        self.seen[base] = n + 1
        slug = f"{base}-{n}" if n else base
        self.toc.append((level, re.sub(r"<[^>]+>", "", body), slug))
        link = f'<a class="hash" href="#{esc(slug)}" aria-label="{esc(f"Link to section: {self.section}")}">#</a>'
        return f'<div class="hd"><h{level} id="{esc(slug)}">{body}</h{level}>{link}</div>'

    def blocks(self, lines, tight=False):
        out, i = [], 0
        while i < len(lines):
            line = lines[i]
            if not line.strip():
                i += 1
                continue
            if m := FENCE.match(line):
                pad, mark, lang = len(m[1]), m[2], m[3].lower()
                body, i = [], i + 1
                while i < len(lines) and not re.match(rf"^\s*{re.escape(mark[0])}{{{len(mark)},}}\s*$", lines[i]):
                    body.append(re.sub(rf"^ {{0,{pad}}}", "", lines[i]))
                    i += 1
                i += 1
                code = "\n".join(body)
                out.append(mermaid_map(code, min(self.level + 1, 6)) if lang == "mermaid" else code_block(code, lang, self.name("Code")))
            elif m := HEADING.match(line):
                out.append(self.heading(len(m[1]), m[2]))
                i += 1
            elif re.match(r"^\s*([-*_])(\s*\1){2,}\s*$", line):
                out.append("<hr>")
                i += 1
            elif line.lstrip().startswith(">"):
                body = []
                while i < len(lines) and lines[i].lstrip().startswith(">"):
                    body.append(re.sub(r"^\s*> ?", "", lines[i]))
                    i += 1
                out.append("<blockquote>" + self.blocks(body) + "</blockquote>")
            elif "|" in line and i + 1 < len(lines) and "|" in lines[i + 1] and TABLE_RULE.match(lines[i + 1]):
                i = self.table(lines, i, out)
            elif ITEM.match(line):
                i = self.list(lines, i, out)
            elif re.match(r"^\s*</?(details|summary)", line, re.I):
                out.append(self.inline(line.strip()))
                i += 1
            else:
                body = [line.strip()]
                i += 1
                while i < len(lines) and lines[i].strip() and not self.interrupts(lines, i):
                    body.append(lines[i].strip())
                    i += 1
                para = self.inline("\n".join(body))
                out.append(para if tight else f"<p>{para}</p>")
        return "\n".join(out)

    @staticmethod
    def interrupts(lines, i):
        line = lines[i]
        item = ITEM.match(line)
        return bool(
            FENCE.match(line)
            or HEADING.match(line)
            or line.lstrip().startswith(">")
            or re.match(r"^\s*</?(details|summary)", line, re.I)
            or (item and item[4] and (not item[2][0].isdigit() or item[2][:-1] == "1"))
        )

    @staticmethod
    def cells(row):
        parts, cur, ticks, k = [], "", False, 0
        row = row.strip()
        row = row[1:] if row.startswith("|") else row
        while k < len(row):
            c = row[k]
            if c == "\\" and row[k + 1 : k + 2] == "|":
                cur, k = cur + "|", k + 2
                continue
            if c == "|":
                parts.append(cur)
                cur = ""
            else:
                cur += c
            k += 1
        if cur.strip():
            parts.append(cur)
        return [p.strip() for p in parts]

    def table(self, lines, i, out):
        head = self.cells(lines[i])
        align = [
            ' class="num"' if a.endswith(":") and not a.startswith(":") else "" for a in self.cells(lines[i + 1])
        ]
        align += [""] * len(head)
        rows, i = [], i + 2
        while i < len(lines) and lines[i].strip() and "|" in lines[i]:
            row = self.cells(lines[i])
            rows.append(row + [""] * (len(head) - len(row)))
            i += 1
        out.append(f'<div class="table" tabindex="0" role="group" aria-label="{esc(self.name("Table"))}"><table><thead><tr>')
        out.append("".join(f'<th scope="col"{align[k]}>{self.inline(c)}</th>' for k, c in enumerate(head)))
        out.append("</tr></thead><tbody>")
        for row in rows:
            out.append("<tr>" + "".join(f"<td{align[k]}>{self.inline(c)}</td>" for k, c in enumerate(row[: len(head)])) + "</tr>")
        out.append("</tbody></table></div>")
        return i

    def list(self, lines, i, out):
        first = ITEM.match(lines[i])
        indent, ordered = len(first[1]), first[2][0].isdigit()
        items, loose = [], False
        while i < len(lines):
            m = ITEM.match(lines[i])
            if not m or len(m[1]) != indent or m[2][0].isdigit() != ordered:
                break
            width = indent + len(m[2]) + min(len(m[3]), 4)
            body, i = [m[4]], i + 1
            while i < len(lines):
                line = lines[i]
                lead = len(line) - len(line.lstrip())
                if not line.strip():
                    nxt = next((l for l in lines[i + 1 :] if l.strip()), "")
                    nlead = len(nxt) - len(nxt.lstrip())
                    if not nxt or nlead <= indent:
                        break
                    body.append("")
                    loose = True
                elif lead > indent:
                    body.append(line[min(lead, width) :])
                elif ITEM.match(line) or self.interrupts(lines, i) or not body[-1]:
                    break
                else:
                    body.append(line.strip())  # lazy continuation
                i += 1
            items.append(body)
            j = i
            while j < len(lines) and not lines[j].strip():
                j += 1
            m = ITEM.match(lines[j]) if j < len(lines) else None
            if j > i and m and len(m[1]) == indent and m[2][0].isdigit() == ordered:
                loose, i = True, j
        tag = "ol" if ordered else "ul"
        start = int(first[2][:-1]) if ordered else 1
        out.append(f'<{tag} start="{start}">' if start != 1 else f"<{tag}>")
        for body in items:
            task = re.match(r"^\[([ xX~])\]\s+(.*)$", body[0])
            if task:
                word = {" ": "Pending", "~": "Partial"}.get(task[1], "Built")
                body = [task[2]] + body[1:]
                out.append(f'<li class="task" data-state="{word.lower()}"><span class="state">{word}</span> {self.blocks(body, True)}</li>')
            else:
                out.append(f"<li>{self.blocks(body, not loose)}</li>")
        out.append(f"</{tag}>")
        return i
