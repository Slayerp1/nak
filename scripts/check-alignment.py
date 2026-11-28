import re
import sys
from pathlib import Path

MIN_FIELDS = 5
MIN_TABLE_ROWS = 5
SKIP_DIRS = {"target", "scratch", "archive", ".git", "node_modules"}
SKIP_ATTRIBUTE = "#[rustfmt::skip]"
STRING_LITERAL = re.compile(r'"(?:[^"\\]|\\.)*"')

STRUCT_START = re.compile(r"^(\s*)(pub(?:\([a-z: ]+\))?\s+)?struct\s+\w+(<[^{]*>)?(\s+where[^{]*)?\s*\{\s*$")
FIELD = re.compile(r"^(\s+)((?:pub(?:\([a-z: ]+\))?\s+)?\w+)\s*:\s*(.+?),(\s*//.*)?$")
TABLE_START = re.compile(r"^\s*(?:pub(?:\([a-z: ]+\))?\s+)?(?:const|static)\s+\w+\s*:\s*[^=]*=\s*(&?\[|&?\[)\s*$")


def main():
    root = Path(__file__).resolve().parent.parent
    fix = "--fix" in sys.argv
    problems = []
    for path in sorted(root.rglob("*.rs")):
        if any(part in SKIP_DIRS for part in path.relative_to(root).parts):
            continue
        original = path.read_text(encoding="utf-8")
        newline = "\r\n" if "\r\n" in original else "\n"
        lines = original.replace("\r\n", "\n").split("\n")
        before = list(lines)
        check_file(path.relative_to(root), lines, fix, problems)
        if fix and lines != before:
            path.write_text(newline.join(lines), encoding="utf-8", newline="")
    for problem in problems:
        print(problem)
    if problems:
        print(f"{len(problems)} alignment problem(s). Run: python scripts/check-alignment.py --fix (tables need a manual edit)")
        return 1
    print("alignment ok")
    return 0


def check_file(path, lines, fix, problems):
    index = 0
    while index < len(lines):
        line = lines[index]
        if STRUCT_START.match(line):
            end = find_closing_brace(lines, index)
            if end is not None:
                body = lines[index + 1:end]
                end += check_struct(path, lines, index, end, body, fix, problems)
                index = end
        elif TABLE_START.match(line):
            check_table(path, lines, index, problems)
        index += 1


def find_closing_brace(lines, start):
    indent = len(lines[start]) - len(lines[start].lstrip())
    for index in range(start + 1, len(lines)):
        line = lines[index]
        if line.strip() == "}" and len(line) - len(line.lstrip()) == indent:
            return index
    return None


def has_skip(lines, start):
    index = start - 1
    while index >= 0:
        stripped = lines[index].strip()
        if stripped == SKIP_ATTRIBUTE:
            return True
        if stripped.startswith("#[") or stripped.startswith("///") or stripped.startswith("//"):
            index -= 1
            continue
        return False
    return False


def check_struct(path, lines, start, end, body, fix, problems):
    fields = []
    for offset, text in enumerate(body):
        stripped = text.strip()
        if stripped == "" or stripped.startswith("//") or stripped.startswith("#["):
            continue
        match = FIELD.match(text)
        if match is None:
            if MIN_FIELDS <= sum(1 for line in body if FIELD.match(line)):
                problems.append(f"{path}:{start + 1}: struct has a field the script cannot read (align by hand): {stripped}")
            return 0
        fields.append((start + 1 + offset, match))
    name = lines[start].strip()
    skipped = has_skip(lines, start)
    if len(fields) < MIN_FIELDS:
        if skipped:
            problems.append(f"{path}:{start + 1}: {len(fields)} fields, #[rustfmt::skip] is only for {MIN_FIELDS} or more: {name}")
        return 0
    one_column = align_fields(fields, lambda match: "")
    aligned = align_fields(fields, parse_visibility)
    # A struct that mixes visibilities aligns each visibility in a separate column, and one column for all fields stays
    # valid too
    misaligned = all(any(lines[i] != text for i, text in layout.items()) for layout in (one_column, aligned))
    if skipped and not misaligned:
        return 0
    problems.append(f"{path}:{start + 1}: {'columns not aligned' if skipped else 'needs #[rustfmt::skip] and aligned columns'}: {name}")
    if not fix:
        return 0
    for line_index, text in aligned.items():
        lines[line_index] = text
    if skipped:
        return 0
    indent = lines[start][: len(lines[start]) - len(lines[start].lstrip())]
    attribute_line = start
    while attribute_line > 0 and lines[attribute_line - 1].strip().startswith(("#[", "///", "//")):
        attribute_line -= 1
    first_attribute = attribute_line
    while first_attribute < start and not lines[first_attribute].strip().startswith("#["):
        first_attribute += 1
    lines.insert(first_attribute, f"{indent}{SKIP_ATTRIBUTE}")
    return 1


def parse_visibility(match):
    name = match.group(2)
    return name.split()[0] if name.startswith("pub") else ""


def align_fields(fields, group_of):
    widths = {}
    for _, match in fields:
        group = group_of(match)
        widths[group] = max(widths.get(group, 0), len(match.group(2)))
    aligned = {}
    for line_index, match in fields:
        comment = match.group(4) or ""
        width = widths[group_of(match)]
        aligned[line_index] = f"{match.group(1)}{match.group(2).ljust(width)} : {match.group(3)},{comment}"
    return aligned


def check_table(path, lines, start, problems):
    end = find_closing_bracket(lines, start)
    if end is None:
        return
    body = [line for line in lines[start + 1:end] if line.strip() and not line.strip().startswith("//")]
    rows = len(body)
    if rows >= MIN_TABLE_ROWS and any(has_columns(line) for line in body) and not has_skip(lines, start):
        problems.append(f"{path}:{start + 1}: table with {rows} rows needs #[rustfmt::skip] and aligned columns: {lines[start].strip()}")


def has_columns(row):
    text = re.sub(STRING_LITERAL, '""', row).strip().rstrip(",")
    brackets = []
    for character in text:
        if character in "([{":
            brackets.append(character)
        elif character in ")]}":
            if brackets:
                brackets.pop()
        elif character == "," and (not brackets or brackets[-1] != "["):
            return True
    return text.endswith("{") or text.endswith("(")


def find_closing_bracket(lines, start):
    indent = len(lines[start]) - len(lines[start].lstrip())
    for index in range(start + 1, len(lines)):
        line = lines[index]
        if line.strip() in ("];", "]") and len(line) - len(line.lstrip()) == indent:
            return index
    return None


if __name__ == "__main__":
    sys.exit(main())
