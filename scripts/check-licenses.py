#!/usr/bin/env python3
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0

"""Checks that docs/licenses/ and THIRD-PARTY-LICENSES match Cargo.lock.

Usage: check-licenses.py [--write]

The list has one row per crate that Cargo.lock takes from a registry or git, or
from vendor/, with the license from that crate's Cargo.toml. A crate with no license field, or
whose locked versions declare different licenses, is listed in GAPS.txt, and its
row is written by hand. Every row's license has to be met by the licenses in
APPROVED, whose texts are in docs/licenses/. A license goes in APPROVED only once
it is approved for distribution.

THIRD-PARTY-LICENSES has the license files of every crate, from a registry,
git or vendor/, that `cargo tree --edges normal` lists for the release targets
in .github/workflows/build.yml, which leaves out dev- and build-dependencies.
Each crate's entry names it without a version, so a version bump doesn't change
it, and links to its crates.io page, its git repository, or its vendor/ folder. Crates whose license files have the same text share one copy
of it. A crate that ships no license file gets the ones from its repository,
which are kept in docs/licenses/upstream/<crate>/. If its repository has none
either, that folder has only a README, and the crate gets the docs/licenses/
text of each license it declares.

Without --write, it exits 1 when the list or THIRD-PARTY-LICENSES is out of
date. --write rewrites the list, GAPS.txt and THIRD-PARTY-LICENSES, and keeps
the hand-written rows.
"""

import csv
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
LICENSES = ROOT / "docs" / "licenses"
LIST = LICENSES / "3rd-party-licenses.csv"
GAPS = LICENSES / "GAPS.txt"
UPSTREAM = LICENSES / "upstream"
VENDOR = ROOT / "vendor"
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
ATTRIBUTION = ROOT / "THIRD-PARTY-LICENSES"
BUILD_WORKFLOW = ROOT / ".github" / "workflows" / "build.yml"
TARGET = re.compile(r"""\s*(?:-\s+)?target:\s*["']?([\w.-]+)["']?\s*(?:#.*)?""")
LICENSE_FILE = re.compile(r"licen[cs]e|copying|copyright|notice", re.IGNORECASE)
SOURCE_FILE = re.compile(r"\.(asm|c|cc|cpp|go|h|hpp|js|pl|py|rs|s|sh|ts)$", re.IGNORECASE)
NOT_SHIPPED = {"benches", "examples", "fuzz", "test", "test-data", "testdata", "tests"}
APPROVED = {
    "Apache-2.0": "Apache-License-2.0.txt",
    "BSD-2-Clause": "bsd-2-clause.txt",
    "BSD-3-Clause": "bsd-3-clause.txt",
    "CDLA-Permissive-2.0": "CDLA-Permissive-2.0.txt",
    "ISC": "ISC.txt",
    "MIT": "MIT.txt",
    "Unicode-3.0": "Unicode-3.0.txt",
}
NO_LICENSE = "no license field"


def cargo(*args):
    return subprocess.run(
        ["cargo", *args], cwd=ROOT, stdout=subprocess.PIPE, text=True, check=True).stdout


def vendored(package):
    return Path(package["manifest_path"]).resolve().is_relative_to(VENDOR)


def third_party_crates(metadata):
    crates = {}
    for package in metadata["packages"]:
        if package["source"] is None and not vendored(package):
            continue
        declared = package["license"]
        crates.setdefault(package["name"], set()).add(
            " ".join(declared.replace("/", " OR ").split()) if declared else NO_LICENSE)
    return crates


def parse(expression):
    tokens = re.findall(r"[()]|[^\s()]+", expression)
    position = 0

    def peek():
        return tokens[position] if position < len(tokens) else None

    def take():
        nonlocal position
        if position == len(tokens):
            raise ValueError(f"incomplete license expression: {expression}")
        position += 1
        return tokens[position - 1]

    def term():
        if peek() == "(":
            take()
            node = either()
            if take() != ")":
                raise ValueError(f"unbalanced license expression: {expression}")
            return node
        # "X+" means X or a later version, and X itself meets it.
        license_id = take().removesuffix("+")
        if peek() == "WITH":
            take()
            return f"{license_id} WITH {take()}"
        return license_id

    def both():
        node = term()
        while peek() == "AND":
            take()
            node = ("AND", node, term())
        return node

    def either():
        node = both()
        while peek() == "OR":
            take()
            node = ("OR", node, both())
        return node

    tree = either()
    if position != len(tokens):
        raise ValueError(f"unexpected text in license expression: {expression}")
    return tree


def covered(node, available):
    if isinstance(node, str):
        return node in available
    left, right = covered(node[1], available), covered(node[2], available)
    return left and right if node[0] == "AND" else left or right


# A target line that doesn't parse fails the check, instead of quietly
# dropping that target's crates from THIRD-PARTY-LICENSES.
def release_targets(problems):
    targets = []
    for number, line in enumerate(BUILD_WORKFLOW.read_text().splitlines(), 1):
        if re.match(r"\s*(?:-\s+)?target:", line):
            match = TARGET.fullmatch(line)
            if match:
                targets.append(match.group(1))
            else:
                problems.append(f".github/workflows/build.yml line {number}: can't read the target")
    if not targets:
        problems.append("no release targets in .github/workflows/build.yml")
    return targets


# cargo tree resolves features the way the release build does. The cargo
# metadata dependency graph also has crates that only dev-dependencies turn on,
# and optional ones that nothing turns on.
def shipped_crates(metadata, targets):
    packages = {(package["name"], package["version"]): package
                for package in metadata["packages"] if package["source"] or vendored(package)}
    shipped = set()
    for target in targets:
        tree = cargo("tree", "--locked", "--edges", "normal", "--target", target,
                     "--prefix", "none", "--format", "{p}")
        for line in tree.splitlines():
            if line.strip():
                name, version = line.split()[:2]
                shipped.add((name, version.removeprefix("v")))
    return [packages[key] for key in sorted(shipped) if key in packages]


def normalized(text):
    lines = text.lstrip("\ufeff").replace("\r\n", "\n").replace("\r", "\n").split("\n")
    return "\n".join(line.rstrip() for line in lines).strip("\n")


def license_files(folder, problems):
    paths = sorted(folder.rglob("*"), key=lambda path: path.relative_to(folder).as_posix())
    texts = []
    for path in paths:
        folders = {part.lower() for part in path.relative_to(folder).parts[:-1]}
        if (not path.is_file() or not LICENSE_FILE.search(path.name)
                or SOURCE_FILE.search(path.name) or folders & NOT_SHIPPED):
            continue
        try:
            text = normalized(path.read_bytes().decode("utf-8"))
        except UnicodeDecodeError:
            problems.append(f"{path}: not UTF-8")
            continue
        if text and text not in texts:
            texts.append(text)
    return texts


def license_texts(package, problems, upstream_used):
    name, version = package["name"], package["version"]
    texts = license_files(Path(package["manifest_path"]).parent, problems)
    if texts:
        return texts
    upstream = UPSTREAM / name
    if not upstream.is_dir():
        problems.append(f"{name} {version}: ships no license file; add the ones from its "
                        f"repository to docs/licenses/upstream/{name}/")
        return []
    upstream_used.add(name)
    texts = license_files(upstream, problems)
    if not texts:
        declared = (package["license"] or "").replace("/", " OR ")
        for token in sorted(set(re.findall(r"[^\s()]+", declared)) - {"AND", "OR", "WITH"}):
            file_name = APPROVED.get(token.removesuffix("+"))
            if file_name and (LICENSES / file_name).is_file():
                texts.append(normalized((LICENSES / file_name).read_text(encoding="utf-8")))
    if not texts:
        problems.append(
            f"{name} {version}: no license file, and no text in docs/licenses/ for "
            f"{package['license'] or NO_LICENSE}")
    return texts


# A crate's crates.io page, its git repository, or its folder under vendor/.
def location(package):
    source = package["source"] or ""
    if source == CRATES_IO:
        return f"https://crates.io/crates/{package['name']}"
    if source.startswith("git+"):
        return source.removeprefix("git+").split("#")[0].split("?")[0]
    if not source:
        return Path(package["manifest_path"]).resolve().parent.relative_to(ROOT).as_posix()
    return package["repository"] or source


def render_attribution(crates, problems):
    groups, upstream_used = {}, set()
    for package in crates:
        entry = f"** {package['name']} - {location(package)}"
        for text in license_texts(package, problems, upstream_used):
            names = groups.setdefault(text, [])
            if entry not in names:
                names.append(entry)
    if crates and UPSTREAM.is_dir():
        for folder in sorted(UPSTREAM.iterdir()):
            if folder.is_dir() and folder.name not in upstream_used:
                problems.append(f"docs/licenses/upstream/{folder.name}/ isn't needed by any "
                                "crate in the release builds; remove it")
    return "\n".join("\n".join(names) + "\n\n" + text + "\n" for text, names in groups.items())


# The order and CRLF line endings the list has always had.
def sort_key(name):
    return name.replace("_", "\x01").replace("-", "\x02") + "\x03"


def render_list(rows):
    return "".join(f'"{name}","{rows[name]}"\r\n' for name in sorted(rows, key=sort_key))


def check(write):
    problems, current = [], {}
    with LIST.open(newline="") as f:
        for number, row in enumerate(csv.reader(f), 1):
            if len(row) == 2:
                current[row[0]] = row[1]
            elif row:
                problems.append(f'3rd-party-licenses.csv line {number} is not "name","license"')

    metadata = json.loads(cargo("metadata", "--locked", "--format-version", "1"))
    rows, gaps = {}, []
    for name, licenses in sorted(third_party_crates(metadata).items()):
        if len(licenses) == 1 and licenses != {NO_LICENSE}:
            rows[name] = next(iter(licenses))
            continue
        gaps.append(name)
        if name in current:
            rows[name] = current[name]
        elif len(licenses) > 1:
            versions = " / ".join(sorted(licenses))
            problems.append(
                f"{name}: its versions declare different licenses ({versions}); add its row by hand")
        else:
            problems.append(
                f"{name}: has no license field; add its row by hand from its license file")

    available = set()
    for license_id, file_name in APPROVED.items():
        if (LICENSES / file_name).is_file():
            available.add(license_id)
        else:
            problems.append(f"docs/licenses/{file_name} ({license_id}) is missing")
    for name, expression in sorted(rows.items()):
        try:
            if not covered(parse(expression), available):
                problems.append(f"{name}: no approved license text covers {expression}")
        except ValueError as error:
            problems.append(f"{name}: {error}")

    targets = release_targets(problems)
    shipped = shipped_crates(metadata, targets) if targets else []
    attribution = render_attribution(shipped, problems)

    new_list = render_list(rows)
    new_gaps = "".join(name + "\n" for name in gaps)
    if write:
        LIST.write_bytes(new_list.encode())
        GAPS.write_bytes(new_gaps.encode())
        ATTRIBUTION.write_bytes(attribution.encode())
    else:
        if not ATTRIBUTION.is_file() or ATTRIBUTION.read_bytes() != attribution.encode():
            problems.append(
                "THIRD-PARTY-LICENSES is out of date; run scripts/check-licenses.py --write")
        for name in sorted(set(rows) - set(current)):
            problems.append(f"{name}: missing from the list")
        for name in sorted(set(current) - set(rows)):
            problems.append(f"{name}: listed, but not in Cargo.lock")
        for name in sorted(set(rows) & set(current)):
            if rows[name] != current[name]:
                problems.append(
                    f"{name}: listed as {current[name]}, but its license is {rows[name]}")
        if GAPS.read_bytes() != new_gaps.encode():
            problems.append(f"GAPS.txt should list: {', '.join(gaps) or 'nothing'}")
        if LIST.read_bytes() != new_list.encode():
            problems.append(
                "3rd-party-licenses.csv is out of date; run scripts/check-licenses.py --write")
    return problems, len(rows), len(shipped)


def main():
    if sys.argv[1:] not in ([], ["--write"]):
        sys.exit("usage: check-licenses.py [--write]")
    try:
        problems, count, shipped = check(write=sys.argv[1:] == ["--write"])
    except (OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"check-licenses.py: {error}")
    for problem in problems:
        print(problem, file=sys.stderr)
    if problems:
        sys.exit(1)
    print(f"docs/licenses/ matches Cargo.lock ({count} crates), and THIRD-PARTY-LICENSES "
          f"lists the {shipped} crate versions in the release builds")


if __name__ == "__main__":
    main()
