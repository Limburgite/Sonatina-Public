"""Collect notices for the actual Windows app + command line dependency graph, offline."""
from pathlib import Path
import json
import re
import subprocess
import sys

BASE = Path(__file__).resolve().parents[1]
TARGET = "x86_64-pc-windows-msvc"
# Data of others inside our own crates: the crate list does not show it.
DATA = [("OpenCC dictionaries", "1.1.9", "Apache-2.0", "https://github.com/BYVoid/OpenCC",
         "Copyright (c) Carbo Kuo (BYVoid) and contributors. Word and character lists, modified: "
         "repacked and shortened, with changes to a few characters.",
         "crates/ams-sing/data/opencc/LICENSE")]


def cargo(*args):
    return subprocess.check_output(["cargo", *args, "--locked", "--offline"], cwd=BASE, encoding="utf-8")


def inventory(packages=("ams-app", "ams-cli"), target=TARGET, features=()):
    graph = cargo("tree", *(x for p in packages for x in ("-p", p)), *features,
                  "--target", target, "--edges", "normal", "--prefix", "none", "--format", "{p}")
    used = {tuple(line.split()[:2]) for line in graph.splitlines() if line}
    meta = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", target, *features))
    records = []
    notices = {}
    seen = set()
    for pkg in sorted(meta["packages"], key=lambda p:(p["name"], p["version"])):
        key = (pkg["name"], "v"+pkg["version"])
        if key not in used:
            continue
        if key in seen:
            raise ValueError(f"ambiguous dependency {key}")
        seen.add(key)
        if pkg["id"] in meta["workspace_members"]:
            continue
        name, version = pkg["name"], pkg["version"]
        folder = Path(pkg["manifest_path"]).parent
        files = []
        for f in sorted(folder.rglob("*")):
            if not f.is_file() or (not (name=="epaint_default_fonts" and f.suffix==".txt") and not re.match(r"^(licen[cs]e|copying|notice|copyright|ofl|unlicense)(?:$|[-_. ])", f.name, re.I)):
                continue
            if f.suffix.lower() in {".rs",".c",".h",".json",".toml",".py",".sh",".lock"} or f.stat().st_size>500000:
                continue
            try:
                content=f.read_text("utf-8-sig").strip()
            except UnicodeError:
                continue
            if content and "\0" not in content:
                title=notices.setdefault(content, "N%04d" % (len(notices)+1))
                files.append([str(f.relative_to(folder)).replace("\\","/"),title])
        records.append(dict(name=name,version=version,spdx=pkg["license"],source=pkg["source"],
                            files=files,origin=pkg["repository"]))
    if seen!=used:
        raise ValueError(f"missing Cargo packages {used-seen}")
    return records, notices


def listing(rows, notices):
    """One entry for every crate; adds standard texts to `notices`."""
    lines = []
    # Some crates publish their SPDX choice without including the workspace
    # licence file. Use the complete standard text, never substitute a
    # copyright statement from a different project.
    mpl=(BASE/"docs"/"MPL-2.0.txt").read_text("utf-8").strip()
    if not mpl.startswith("Mozilla Public License Version 2.0") or "Exhibit B" not in mpl:
        raise ValueError("Invalid MPL-2.0 text")
    notices[ mpl ]="MPL-2.0"
    apache=next(n for t,n in notices.items() if t.startswith("Apache License") and "END OF TERMS AND CONDITIONS" in t and "January 2004" in t)
    boost=next((n for t,n in notices.items() if t.startswith("Boost Software License - Version 1.0") and "LIABILITY" in t), None)
    missing=[]
    for row in rows:
        name,version=row["name"],row["version"]
        lines.append(f'{name} {version}   {row["spdx"]}')
        if row["source"]=="registry+https://github.com/rust-lang/crates.io-index":
            lines.append(f"  Source: https://crates.io/api/v1/crates/{name}/{version}/download")
        else:
            missing.append(name+" origin")
        if not row["files"]:
            standard={"MIT OR Apache-2.0":apache, "Apache-2.0":apache, "MPL-2.0":"MPL-2.0", "BSL-1.0":boost}.get(row["spdx"])
            if standard:
                row["files"].append(["Standard licence text for declared SPDX identifier",standard])
        if not row["files"] or not row["spdx"]:
            missing.append(name+" notice")
        lines.extend(f"  [{number}] {file}" for file,number in row["files"])
    return lines, missing


def main():
    rows, notices = inventory()
    out = Path(sys.argv[1])
    out.parent.mkdir(parents=True,exist_ok=True)
    lines = ["Sonatina | Rust components | Windows x64 | app and command line",
             "This notice covers the normal Cargo dependency graph, including proc macros.",
             "It does not cover separately installed models, software or codecs.",
             "The following MPL-2.0 components are available in source form from the",
             "version-specific source links listed below. MPL terms apply to those files.",
             "https://www.mozilla.org/MPL/2.0/", ""]
    more, missing = listing(rows, notices)
    lines += more
    lines += ["", "Data files compiled into the programs", ""]
    for name,version,spdx,source,note,licence in DATA:
        text=(BASE/licence).read_text("utf-8").strip()
        if not text.startswith("Apache License") or "END OF TERMS AND CONDITIONS" not in text:
            raise ValueError("Invalid licence text: "+licence)
        number=notices.setdefault(text, "N%04d" % (len(notices)+1))
        lines += [f"{name} {version}   {spdx}", f"  Source: {source}", "  "+note, f"  [{number}] LICENSE"]
    for content,title in notices.items():
        lines.append(f"\n[{title}]\n{content}")
    out.write_text("\n".join(lines)+"\n",encoding="utf-8")
    print(len(rows),"external crates,",len(notices),"distinct notice texts,",len(missing),"manual checks")
    print("MPL", [r["name"] for r in rows if "MPL" in str(r["spdx"])])
    if len(sys.argv)>2:
        Path(sys.argv[2]).write_text(json.dumps(rows,ensure_ascii=False,indent=2),encoding="utf-8")
    if missing:
        print("Review:",", ".join(missing))
        sys.exit(1)


if __name__ == "__main__":
    main()
