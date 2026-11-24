#!/usr/bin/env python3
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0

"""Writes a wheel that installs one executable as the `cscf` command.

Usage: make-wheel.py <executable> <version> <license> <platform-tag> <out-dir>

pip installs files under <name>-<version>.data/scripts/ into the environment's
bin (Scripts on Windows) directory, so the wheel needs no Python code. The
repo's LICENSE, NOTICE and THIRD-PARTY-LICENSES go in the .dist-info
directory. The wheel's file and directory names spell the name with _ for -,
as the wheel format requires.
"""

import base64
import hashlib
import re
import sys
import zipfile
from pathlib import Path

NAME = "aws-continuum-supply-chain-firewall"
FILE_NAME = NAME.replace("-", "_")
SUMMARY = "Continuum For Software Supply Chain blocks malicious packages at install time."
AUTHOR = "AWS Continuum"
AUTHOR_EMAIL = "aws-continuum-open-source@amazon.com"
CLASSIFIERS = (
    "Development Status :: 5 - Production/Stable",
    "Environment :: Console",
    "Intended Audience :: Developers",
    "Operating System :: MacOS",
    "Operating System :: Microsoft :: Windows",
    "Operating System :: POSIX :: Linux",
    "Programming Language :: Rust",
    "Topic :: Security",
    "Topic :: Software Development :: Build Tools",
)
URL = "https://github.com/AWS-Continuum/continuum-supply-chain-firewall"
LICENSE = Path(__file__).resolve().parent.parent / "LICENSE"
THIRD_PARTY = LICENSE.with_name("THIRD-PARTY-LICENSES")
NOTICE = LICENSE.with_name("NOTICE")
README = LICENSE.with_name("README.md")


def record_entry(path, data):
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=")
    return f"{path},sha256={digest.decode()},{len(data)}"


def readme():
    # PyPI shows the README without the repo, so relative links would break.
    text = README.read_text(encoding="utf-8")
    return re.sub(
        r"\]\((?!https?://|#|mailto:)([^)]+)\)",
        lambda link: f"]({URL}/{'tree' if link[1].endswith('/') else 'blob'}/HEAD/{link[1]})",
        text,
    ).encode()


def main():
    executable, version, license_id, platform_tag, out_dir = sys.argv[1:]
    executable = Path(executable)
    dist_info = f"{FILE_NAME}-{version}.dist-info"
    tags = "".join(f"Tag: py3-none-{tag}\n" for tag in platform_tag.split("."))
    files = {
        f"{FILE_NAME}-{version}.data/scripts/{executable.name}": (executable.read_bytes(), 0o755),
        f"{dist_info}/METADATA": (
            (
                f"Metadata-Version: 2.1\nName: {NAME}\nVersion: {version}\nSummary: {SUMMARY}\n"
                f"Home-page: {URL}\nAuthor: {AUTHOR}\nAuthor-email: {AUTHOR} <{AUTHOR_EMAIL}>\n"
                f"License: {license_id}\n"
                + "".join(f"Classifier: {classifier}\n" for classifier in CLASSIFIERS)
                + f"Project-URL: Repository, {URL}\n"
                "Description-Content-Type: text/markdown\n\n"
            ).encode()
            + readme(),
            0o644,
        ),
        f"{dist_info}/LICENSE": (LICENSE.read_bytes(), 0o644),
        f"{dist_info}/NOTICE": (NOTICE.read_bytes(), 0o644),
        f"{dist_info}/THIRD-PARTY-LICENSES": (THIRD_PARTY.read_bytes(), 0o644),
        f"{dist_info}/WHEEL": (
            f"Wheel-Version: 1.0\nGenerator: make-wheel.py\nRoot-Is-Purelib: false\n{tags}".encode(),
            0o644,
        ),
    }
    record = [record_entry(path, data) for path, (data, _) in files.items()]
    record.append(f"{dist_info}/RECORD,,")
    files[f"{dist_info}/RECORD"] = ("\n".join(record).encode() + b"\n", 0o644)

    wheel = Path(out_dir) / f"{FILE_NAME}-{version}-py3-none-{platform_tag}.whl"
    with zipfile.ZipFile(wheel, "w") as archive:
        for path, (data, mode) in files.items():
            entry = zipfile.ZipInfo(path, date_time=(1980, 1, 1, 0, 0, 0))
            entry.external_attr = (0o100000 | mode) << 16
            entry.compress_type = zipfile.ZIP_DEFLATED
            archive.writestr(entry, data)
    print(wheel)


if __name__ == "__main__":
    main()
