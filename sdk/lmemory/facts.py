"""Conservative, model-facing projection of a CitationView and its source verification.

Only merge identical complete sentences or an exact verified prefix from the same
source and line. Never infer that two amounts, dates or decisions mean the same thing.
The caller retains the original view for source links and audit.
"""
import re

_CITATION = re.compile(r"^(\[\d+\])(.*?) log/imported(.*)$")
_ROLE = re.compile(r"^  L(\d+): (- \*\*(?:问|Q)\*\*[:：]|\*\*(?:答|A)\*\*[:：])(.*)$")
_BOUNDARY = re.compile(r"(?<=[。！？])|(?<=[.!?])(?=\s)")
_CONTEXT = re.compile(r"^ L(\d+) \(context\)$")


def _sentences(body):
    # Code and tables are not sentence streams.
    return [body] if any(c in body for c in ("`", "|", "://")) else _BOUNDARY.split(body)


def _source_rows(view):
    ref = None
    for row in view.text.split("\n"):
        citation = _CITATION.fullmatch(row)
        if citation and citation[1] in view.sources:
            ref = citation[1]
        elif not row.startswith("  "):
            ref = None
        yield ref, row


def fact_context(view, verification=None, *, previous=None, concise=False):
    """Return readable quoted facts. Repeated facts refer to visible lines, never a hidden codebook."""
    # Compact only the renderer's own envelope. Never rewrite evidence, conflict or scope notes.
    first = "memory: related (quote evidence; verify partial answers)"
    last = "open_page: verify by line; repeat with route=search for context"
    compact = concise and view.text.startswith(first + "\n") and view.text.endswith("\n" + last)
    output = []
    known = {}
    repeated = {(previous.sources[ref], row): ref for ref, row in _source_rows(previous)
                if ref and _ROLE.fullmatch(row)} if previous else {}
    verified = None
    if verification:
        verified = " ".join(line.strip() for line in verification["content"].splitlines() if line.strip())
    short_header = False
    for source, row in _source_rows(view):
        citation = _CITATION.fullmatch(row)
        if citation and source:
            ref, title, meta = citation.groups()
            link = _CONTEXT.fullmatch(meta)
            short_header = compact and not title and not meta
            if compact and link:
                output.append(f"{ref}L{link[1]} context:{title}")
            else:
                output.append(f"{ref}{title} L{link[1]} (context)" if link else f"{ref}{title}{meta}")
            continue
        match = _ROLE.fullmatch(row) if source else None
        prefix = output.pop() if short_header and match else ""
        short_header = False
        if not match:
            if compact and row == first and not output:
                row = "memory: related; quote lines; verify gaps via route=search."
                if view.sources:
                    row += " [n]=imported log"
            elif compact and row in ("recall:", last):
                continue
            elif row == "recall:" and view.sources:
                row = "recall: [n]=imported log"
            output.append(row)
            continue

        line, role, body = match.groups()
        label = f"{prefix}L{line}"
        prior = repeated.get((view.sources[source], row))
        if prior and verified is None and len(body) > 32:
            output.append(f"{label} = previous {prior} L{line}")
            continue
        if role.startswith("-"):
            output.append(f"{label} Q:{body}")
            continue
        if (verified is not None and view.sources[source] == verification["path"]
                and int(line) == verification["line"]):
            # Retain the exact join boundary, including a partial word at a clipped edge.
            quoted = role + body
            if quoted.endswith("…") and verified.startswith(quoted[:-1]):
                body = body[:-1] + verified[len(quoted)-1:] + "…"
                verified = None
            elif quoted.startswith(verified):
                verified = None

        parts = []
        for ordinal, statement in enumerate(_sentences(body), 1):
            fact = statement.strip()
            if (len(fact) >= 32 and fact.endswith(("。", "！", "？", ".", "!", "?"))
                    and "…" not in fact and fact in known and known[fact][:2] != (source, line)):
                old_ref, old_line, position = known[fact]
                parts.append(f" (= {old_ref} L{old_line} #{position}) ")
            else:
                parts.append(statement)
                if len(fact) >= 32:
                    known.setdefault(fact, (source, line, ordinal))
        output.append(f"{label} A:{''.join(parts)}")
    if verified is not None:
        # Unknown layout, time label or non-prefix window: supply the whole read, not a guessed diff.
        path = verification["path"]
        if compact:
            path = next((ref for ref, target in view.sources.items() if target == path), path)
        output.append(f"Read {path} L{verification['line']}: {verification['content']}")
    return "\n".join(output)
