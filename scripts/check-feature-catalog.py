#!/usr/bin/env python3
"""Validate the feature register and local Markdown destinations, without network.

The Markdown scanner supports fenced blocks, inline code, inline/reference links,
ATX headings and explicit HTML anchors. It is deliberately not a Markdown renderer.
Repository-wide findings are diagnostics, not proof that external links work.
"""
import argparse
import html
import json
from pathlib import Path
import re
import subprocess
import sys
from urllib.parse import unquote, urlsplit


def prose(text):
    lines, fence = [], None
    for line in text.splitlines():
        marker = re.match(r"^\s*(`{3,}|~{3,})", line)
        if marker:
            token = marker[1]
            if fence is None:
                fence = token
            elif token[0] == fence[0] and len(token) >= len(fence):
                fence = None
            lines.append("")
        else:
            lines.append("" if fence else line)
    return "\n".join(lines)


def links(text):
    text = re.sub(r"(`+).*?\1", "", prose(text))
    definitions = dict(re.findall(r"(?m)^\s*\[([^\]]+)\]:\s*<?([^\s>]+)>?", text))
    destinations = [m[1] for m in re.finditer(r"!?\[[^\]\n]*\]\(<?([^\s)>]+)>?(?:\s+\"[^\"]*\")?\)", text)]
    for label, ref in re.findall(r"(?<!!)\[([^\]\n]+)\]\[([^\]\n]*)\]", text):
        key = ref or label
        if key in definitions:
            destinations.append(definitions[key])
    return destinations


def visible(text):
    text = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", text)
    text = re.sub(r"<[^>]*>", "", text)
    text = re.sub(r"[`*~]", "", text)
    text = re.sub(r"(?<!\w)_([^_]+)_(?!\w)", r"\1", text)
    return html.unescape(text.replace("\\|", "|").replace("|", "").strip())


def anchors(text):
    result, counts = set(), {}
    text = prose(text)
    for line in text.splitlines():
        match = re.match(r"^ {0,3}#{1,6}\s+(.+?)(?:\s+#+)?\s*$", line)
        if match:
            title = visible(match[1]).lower()
            slug = re.sub(r"[^\w\- ]", "", title).replace(" ", "-")
            count = counts.get(slug, 0)
            counts[slug] = count + 1
            result.add(slug + (f"-{count}" if count else ""))
    result.update(re.findall(r'<(?:a|[a-z]+)\b[^>]*\b(?:id|name)=["\']([^"\']+)["\']', text))
    return result


def local_target(root, source, url_path):
    path = unquote(url_path)
    if not path:
        return source.resolve()
    if path.startswith("/"):
        return (root / path.lstrip("/")).resolve()
    return (source.parent / path).resolve()


def destination_error(root, source, destination, require_local=False, require_markdown_file=False):
    parsed = urlsplit(destination)
    if parsed.scheme or parsed.netloc:
        return "authority must be a repository-local path" if require_local else None
    target = local_target(root, source, parsed.path)
    if not target.is_relative_to(root.resolve()):
        return "destination escapes repository"
    if not target.exists():
        return "missing path"
    if require_markdown_file and (not parsed.path or target.suffix.lower() != ".md" or not target.is_file()):
        return "destination must name a Markdown file"
    if parsed.fragment and target.suffix.lower() == ".md":
        if unquote(parsed.fragment) not in anchors(target.read_text()):
            return "missing anchor"
    return None


def table_rows(path):
    rows, active = [], False
    for number, line in enumerate(prose(path.read_text()).splitlines(), 1):
        if not line.startswith("|"):
            active = False
            continue
        fields = [cell.strip().replace("\\|", "|") for cell in re.split(r"(?<!\\)\|", line.strip().strip("|"))]
        if fields and fields[0] == "ID":
            active = True
        elif active and not all(re.fullmatch(r"[: -]+", cell) for cell in fields):
            rows.append((number, fields, line))
    return rows


def authority_location(path):
    return path.parts[:1] == ("docs",) or path.name in {"README.md", "AGENTS.md", "CLAUDE.md"}


def validate(root, catalog=None, acceptance=None):
    catalog = catalog or root / "docs/reference/feature-catalog.md"
    acceptance = acceptance or root / "docs/verification/feature-acceptance.md"
    errors, ids = [], set()
    if not catalog.is_file() or not acceptance.is_file():
        return ["feature catalog or acceptance map missing"]
    rows = table_rows(catalog)
    if not rows:
        errors.append("feature catalog has no recognized feature rows")
    mapped = {}
    for number, fields, _ in table_rows(acceptance):
        key = fields[0].strip("`")
        if key in mapped:
            errors.append(f"acceptance:{number}: duplicate ID {key}")
        mapped[key] = fields
    for number, fields, line in rows:
        key = fields[0].strip("`")
        prefix = f"catalog:{number}:{key}"
        if not re.fullmatch(r"F-[A-Z]+-[0-9]{3}", key):
            errors.append(f"{prefix}: invalid feature ID")
        if key in ids:
            errors.append(f"{prefix}: duplicate ID")
        ids.add(key)
        if len(fields) != 4:
            errors.append(f"{prefix}: expected ID, level, boundary, authority columns")
            continue
        level = fields[1].strip("`")
        if level not in {"L1", "L2", "L3", "L4", "L5", "U"}:
            errors.append(f"{prefix}: invalid level {level}")
        if len(visible(line)) > 100:
            errors.append(f"{prefix}: visible row exceeds 100 characters ({len(visible(line))})")
        if not visible(fields[2]):
            errors.append(f"{prefix}: empty feature boundary")
        sources = links(fields[3])
        if not sources:
            errors.append(f"{prefix}: no authority link")
        for link in sources:
            target = local_target(root, catalog, urlsplit(link).path)
            if target.suffix != ".md" or target in {catalog.resolve(), acceptance.resolve()} or not target.is_file():
                errors.append(f"{prefix}: authority must be a Markdown contract, not a register or directory")
            elif target.is_relative_to(root.resolve()) and not authority_location(target.relative_to(root.resolve())):
                errors.append(f"{prefix}: authority belongs under docs/ or in README.md, AGENTS.md, CLAUDE.md: {link}")
            error = destination_error(root, catalog, link, require_local=True)
            if error:
                errors.append(f"{prefix}: {error}: {link}")
        if level in {"L1", "L2", "L3", "L4"}:
            evidence = mapped.get(key)
            if not evidence:
                errors.append(f"{prefix}: missing acceptance mapping")
            elif len(evidence) != 5 or not evidence[3] or (not links(evidence[3]) and not re.search(r"缺口[：:]\s*\S+", evidence[3])):
                errors.append(f"{prefix}: acceptance needs evidence link or explicit gap")
        if level == "U":
            evidence = mapped.get(key, [])
            if len(evidence) != 5 or not re.search(r"缺口[：:]\s*[^|]*(?:评级|分级)", evidence[3]):
                errors.append(f"{prefix}: U requires explicit rating gap")
        if key in mapped:
            evidence = mapped[key]
            if len(evidence) != 5 or not visible(evidence[1]) or not visible(evidence[4]):
                errors.append(f"{prefix}: implementation and verification status must be nonempty")
            canonical = lambda source, link: str(local_target(root, source, urlsplit(link).path)) + "#" + unquote(urlsplit(link).fragment)
            actual = {canonical(acceptance, link) for link in links(evidence[2])} if len(evidence) >= 3 else set()
            expected = {canonical(catalog, link) for link in sources}
            if not actual or actual != expected:
                errors.append(f"{prefix}: acceptance contract differs from catalog authority")
    for key in mapped.keys() - ids:
        errors.append(f"acceptance: unknown feature ID {key}")
    for path in (catalog, acceptance):
        for link in links(path.read_text()):
            error = destination_error(root, path, link)
            if error:
                errors.append(f"{path.relative_to(root)}: {error}: {link}")
    return sorted(set(errors))


def repository_markdown(root):
    output = subprocess.check_output(
        ["git", "ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", ":(icase)*.md"],
        cwd=root,
    )
    return [Path(name) for name in output.decode().split("\0") if name and (root / name).is_file()]


# Match named contracts and declared document authority. Ordinary tutorials and
# investigation notes outside docs/ need neither a registration nor an exception.
AUTHORITY_NAME = re.compile(
    r"(?:^|[-_. ])(?:architecture|design|specs?|specification|contracts?|standards?|"
    r"governance|glossary|ownership-model|compatibility|acceptance|validation|verification|evidence)(?:[-_. ]v?\d+)?$"
    r"|^(?:design|specs?|specification|contracts?|standards?|governance|glossary)[-_. ]"
)
AUTHORITY_DECLARATION = re.compile(
    r"^(?:>\s*)?(?:#\s+[^\n]*(?:权威(?:设计|文档|规范|契约)|架构规范|领域语言|canonical (?:design|contract|specification))"
    r"|(?:本(?:文档?|文件|章)|此文档)(?:是|为|作为)[^。\n]{0,65}(?:权威|唯一事实源|唯一契约|现行规范)"
    r"|this (?:document|file|page) (?:is|serves as) (?:the |an? )?(?:canonical|authoritative|single source of truth)"
    r"|(?:状态|status|authority)\s*[:：]\s*(?:现行设计|已批准(?:的)?目标设计|canonical|authoritative|approved design))",
    re.I | re.M,
)
RUNTIME_MARKDOWN = re.compile(
    r"(?:\.claude/(?:agents/[^/]+|skills/[^/]+/(?:SKILL|REPORT-TEMPLATE|references/.+))"
    r"|examples/[^/]+/(?:\.peri/meta/[^/]+|\.claude/agents/[^/]+|skills/[^/]+/(?:SKILL|references/.+))"
    r"|mcp-packages/(?:common/src/agents/[^/]+|workspace/src/resources/builtin/(?:agents/[^/]+|skills/[^/]+/SKILL))"
    r"|(?:mcp-packages/(?:web/src|workspace/src(?:/filesystem)?)|peri-agent/src/agent/compact_v2"
    r"|peri-middlewares/src/(?:tools|subagent(?:/tool)?))/descriptions/[^/]+"
    r"|peri-middlewares/prompts/sections/[^/]+|peri-tui/prompts/[^/]+)\.md"
)


def authority_placement_errors(root):
    errors = []
    for path in repository_markdown(root):
        if authority_location(path) or RUNTIME_MARKDOWN.fullmatch(path.as_posix()):
            continue
        if re.fullmatch(r"(?:change[-_]?log|licen[sc]e|copying|notices?)(?:[-.][\w.-]+)?", path.stem, re.I):
            continue
        if not (root / path).resolve().is_relative_to(root.resolve()):
            errors.append(f"authority: Markdown symlink escapes repository: {path}")
            continue
        stem = path.stem.lower()
        instructional = re.search(r"(?:^|[-_. ])(?:example|tutorial|walkthrough|guide|release-notes?)(?:$|[-_. ])", stem)
        conventional = (
            path.name == "CONTEXT.md"
            or (AUTHORITY_NAME.search(stem) and not instructional)
            or any(part.lower() in {"spec", "standards", "contracts", "governance", "design"} for part in path.parts[:-1])
        )
        if conventional or AUTHORITY_DECLARATION.search(prose((root / path).read_text()[:3500]).replace("**", "")):
            errors.append(f"authority: move project authority to docs/: {path}")
    return errors


def scan(root):
    findings = []
    for path in repository_markdown(root):
        relative = path.as_posix()
        source = root / path
        for link in links(source.read_text()):
            error = destination_error(root, source, link)
            if error:
                findings.append({"source": relative, "destination": link, "error": error})
    return sorted(findings, key=lambda item: (item["source"], item["destination"]))


def inventory_errors(root, inventory, expected):
    baseline, seen, errors = set(expected), set(), []
    for number, line in enumerate(prose(inventory.read_text()).splitlines(), 1):
        if not line.startswith("|"):
            continue
        fields = [cell.strip() for cell in line.strip("|").split("|")]
        if fields == ["文档", "处置", "理由与结果"] or all(re.fullmatch(r"[: -]+", cell) for cell in fields):
            continue
        at = f"inventory:{number}"
        if len(fields) != 3:
            errors.append(f"{at}: malformed row")
            continue
        document, disposition, reason = fields
        link = re.fullmatch(r"\[([^\]]+)\]\(([^\s)]+)\)", document)
        retired = re.fullmatch(r"`([^`]+)`（(基线中的历史路径|#[0-9]+ 后已删除)）", document)
        if link:
            path, href = link.groups()
            error = destination_error(root, inventory, href, require_local=True, require_markdown_file=True)
            if error:
                errors.append(f"{at}: {error}: {href}")
        elif retired:
            path, annotation = retired.groups()
            if path not in baseline:
                errors.append(f"{at}: deleted path absent from baseline: {path}")
            elif (root / path).exists() or (root / path).is_symlink():
                errors.append(f"{at}: historical path still exists: {path}")
            if annotation == "基线中的历史路径" and disposition != "删除":
                errors.append(f"{at}: historical entry needs deletion disposition or later deletion issue: {path}")
        else:
            errors.append(f"{at}: expected a document link or annotated deletion: {document}")
            continue
        if path in seen:
            errors.append(f"{at}: duplicate path {path}")
        seen.add(path)
        if disposition not in {"保留", "改写", "合并", "归档", "删除"} or not reason:
            errors.append(f"{at}: missing disposition/reason {path}")
    errors.extend(f"inventory: missing baseline document {path}" for path in sorted(baseline - seen))
    return errors


def check_inventory(root):
    inventory = root / "docs/verification/authority-inventory-446.md"
    if not inventory.is_file():
        return ["inventory missing"]
    match = re.search(r"基线：`([0-9a-f]{40})`", inventory.read_text())
    if not match:
        return ["inventory baseline SHA missing"]
    try:
        tracked = subprocess.check_output(["git", "ls-tree", "-r", "--name-only", match[1]], cwd=root, stderr=subprocess.PIPE).decode().splitlines()
    except subprocess.CalledProcessError:
        return ["inventory baseline unavailable; fetch its commit history before checking"]
    expected = [p for p in tracked if p.endswith(".md") and ("/" not in p or p.startswith(("docs/", "npm-packages/")) or (p.endswith("/README.md") and p.count("/") <= 2))]
    return inventory_errors(root, inventory, expected)


def design_layout_errors(root):
    design = (root / "docs/design").resolve()
    index = design / "README.md"
    if not index.is_file():
        return ["design: missing docs/design/README.md"]
    documents = set(design.rglob("*.md"))
    if documents == {index}:
        return ["design: no numbered chapters"]
    errors, numbers = [], {}
    for path in sorted(documents - {index}):
        chapter = re.fullmatch(r"([0-9]{2})-[a-z0-9]+(?:-[a-z0-9]+)*\.md", path.name)
        if not chapter or path.parent != design:
            errors.append(f"design: expected NN-slug.md: {path.relative_to(design)}")
            continue
        number = chapter[1]
        if number in numbers:
            errors.append(f"design: duplicate number {number}: {numbers[number]} and {path.name}")
        numbers[number] = path.name

    visited, pending = set(), [index]
    while pending:
        source = pending.pop()
        if source in visited:
            continue
        visited.add(source)
        for link in links(source.read_text()):
            parsed = urlsplit(link)
            if parsed.scheme or parsed.netloc:
                continue
            target = local_target(root, source, parsed.path)
            if target in documents:
                pending.append(target)
            elif target.is_relative_to(design) and target.suffix == ".md":
                errors.append(f"design: missing document: {source.name} -> {link}")
    errors.extend(f"design: unreachable from README.md: {path.relative_to(design)}" for path in sorted(documents - visited))
    return errors


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--inventory", action="store_true", help="check baseline authority inventory coverage")
    parser.add_argument("--scan-links", action="store_true", help="report all tracked Markdown link findings as JSON; exit nonzero on findings")
    args = parser.parse_args()
    if args.scan_links:
        result = scan(args.root)
    elif args.inventory:
        result = check_inventory(args.root)
    else:
        result = validate(args.root) + design_layout_errors(args.root) + authority_placement_errors(args.root)
    if args.scan_links:
        print(json.dumps(result, ensure_ascii=False, indent=2))
    elif result:
        print("\n".join(result))
    else:
        print("Documentation: PASS (structure and destinations; not runtime acceptance)")
    return bool(result)


if __name__ == "__main__":
    sys.exit(main())
