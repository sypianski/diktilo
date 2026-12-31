#!/usr/bin/env python3
"""Licence notices of everything linked into the public package.

Rust crates come from `cargo metadata` (normal dependencies of diktilo-cli for the target) with the licence files
from their sources; `--native` adds the texts collected by build-whisper-server.sh. A crate without a licence
file is listed with its SPDX expression and a link; a crate without any licence is an error.
"""
import argparse
import json
import pathlib
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
FONT = ROOT / "crates/diktilo-core/assets/AlegreyaSans-LICENSE.txt"


MIT = """Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated
documentation files (the "Software"), to deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit
persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the
Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE
WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR
COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR
OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE."""


def crates(target):
    meta = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target], cwd=ROOT))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] == "diktilo-cli"]
    seen = set()
    while todo:
        i = todo.pop()
        if i in seen:
            continue
        seen.add(i)
        for d in nodes[i]["deps"]:
            if any(k["kind"] != "dev" for k in d["dep_kinds"]):
                todo.append(d["pkg"])
    return sorted((packages[i] for i in seen if packages[i]["source"]), key=lambda p: (p["name"], p["version"]))


def licence_files(package):
    root = pathlib.Path(package["manifest_path"]).parent
    names = ("license", "licence", "copying", "notice", "unlicense", "copyright")
    return sorted(f for f in root.iterdir() if f.is_file() and f.name.lower().startswith(names))


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--target", required=True)
    ap.add_argument("--native", type=pathlib.Path, required=True)
    args = ap.parse_args()

    texts = {}  # text -> names that use it
    listing, missing = [], []
    for p in crates(args.target):
        name = f"{p['name']} {p['version']}"
        files = licence_files(p)
        if not p["license"] and not files:
            missing.append(name)
        link = p["repository"] or f"https://crates.io/crates/{p['name']}"
        listing.append(f"  {name} — {p['license'] or 'see text'} — {link}")
        for f in files:
            texts.setdefault(f.read_text(errors="replace").strip(), []).append(name)
    if missing:
        sys.exit(f"crates without a licence: {', '.join(missing)}")
    native = sorted(args.native.glob("*.txt"))
    if not native:
        sys.exit(f"no licence texts in {args.native}")

    rule = "=" * 80
    print("Diktilo for Linux is licensed under the GNU General Public License v3.0 (see LICENSE).")
    print("This package also contains the software and the font listed below, under their own licences.\n")
    print("whisper-server (separate program):")
    print("  whisper.cpp and ggml — MIT — https://github.com/ggml-org/whisper.cpp")
    print("  cpp-httplib — MIT — https://github.com/yhirose/cpp-httplib")
    print("  JSON for Modern C++ — MIT — https://github.com/nlohmann/json")
    print("  miniaudio — MIT-0 or public domain — https://github.com/mackron/miniaudio")
    print("  SPIRV-Headers, Vulkan-Headers — MIT / Apache-2.0 — https://github.com/KhronosGroup")
    print("  libc++, libc++abi, libunwind, compiler-rt — Apache-2.0 WITH LLVM-exception — https://llvm.org")
    print("\ndiktilo:")
    print("  Alegreya Sans (font) — SIL Open Font License 1.1 — https://github.com/huertatipografica/Alegreya-Sans")
    print("  musl libc — MIT — https://musl.libc.org")
    print("  Rust standard library — MIT OR Apache-2.0 — https://www.rust-lang.org")
    print("\n".join(listing))
    print("\nThe speech model is not part of this package; `diktilo setup` downloads it from")
    print("https://huggingface.co/ggerganov/whisper.cpp (OpenAI Whisper weights, MIT).")
    sections = [(f.stem, f.read_text(errors="replace").strip()) for f in native]
    # single-header libraries inside whisper.cpp/examples, which carry only a short notice
    sections.append(("cpp-httplib", "MIT License\n\nCopyright (c) 2025 Yuji Hirose\n\n" + MIT))
    sections.append(("JSON for Modern C++", "MIT License\n\nCopyright (c) 2013-2022 Niels Lohmann\n\n" + MIT))
    sections.append(("Alegreya Sans", FONT.read_text().strip()))
    sections += [(", ".join(names), text) for text, names in texts.items()]
    for title, text in sections:
        print(f"\n{rule}\n{title}\n{rule}\n{text}")


main()
