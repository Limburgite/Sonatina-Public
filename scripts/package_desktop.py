"""Assemble the Windows download from explicit inputs, without walking a user tree.

After building both release executables, run from the repository root with
python -I -B scripts/package_desktop.py
Use --bin-dir for a different build destination, --python-zip for the
official embedded CPython archive, and --flash-files for local licenses.
The build needs the Rust crate cache for cargo tree and cargo metadata.
"""
import argparse
import hashlib
import io
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import urllib.request
import zipfile

ROOT = Path(__file__).resolve().parents[1]
NAME = "Sonatina-Desktop-0.1.4-Windows-x64.zip"
PYTHON = "https://www.python.org/ftp/python/3.12.10/python-3.12.10-embed-amd64.zip"
PYTHON_SHA = "4acbed6dd1c744b0376e3b1cf57ce906f9dc9e95e68824584c8099a63025a3c3"


def verified(path, url, expected):
    if path:
        data = path.read_bytes()
    else:
        with urllib.request.urlopen(url, timeout=90) as response:
            data = response.read()
    if hashlib.sha256(data).hexdigest() != expected:
        raise ValueError(f"Checksum mismatch for {url}")
    return data


def write(archive, name, data):
    if name.startswith("/") or "\\" in name or ":" in name or ".." in name.split("/"):
        raise ValueError("Invalid archive entry")
    info = zipfile.ZipInfo("Sonatina/" + name, date_time=(2026, 1, 1, 0, 0, 0))
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = 0o644 << 16
    archive.writestr(info, data)


def package(args, notices, zip_path):
    lock = json.loads((ROOT / "setup/flash-lock.json").read_text("utf8"))
    embedded = verified(args.python_zip, PYTHON, PYTHON_SHA)
    with zipfile.ZipFile(zip_path, "x") as archive:
        for name in ("Sonatina.exe", "ams.exe"):
            write(archive, name, (args.bin_dir / name).read_bytes())
        for name in ("LICENSE", "NOTICE", "setup/setup_flash.py", "setup/flash-lock.json",
                     "docs/Start-Here.txt", "Setup-Flash.cmd"):
            data = (ROOT / name).read_bytes()
            if name.endswith(".cmd"):
                data = data.replace(b"\r\n", b"\n").replace(b"\n", b"\r\n")
            write(archive, name.removeprefix("docs/"), data)
        write(archive, "licenses/Third-Party-Notices.txt", notices.read_bytes())
        with zipfile.ZipFile(io.BytesIO(embedded)) as python:
            for name in python.namelist():
                write(archive, "setup/python/" + name, python.read(name))
        for name in ("LICENSE", "LICENSE-APACHE-2.0.txt"):
            sha = next(f["sha256"] for f in lock["model"] if f["file"] == name)
            url = "https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/resolve/" + lock["revision"] + "/" + name
            data = verified(args.flash_files / name if args.flash_files else None, url, sha)
            write(archive, "licenses/ACE-Music-" + ("LICENSE.txt" if name == "LICENSE" else name), data)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--out", type=Path, default=ROOT / "dist")
    parser.add_argument("--bin-dir", type=Path, default=ROOT / "target/release")
    parser.add_argument("--python-zip", type=Path)
    parser.add_argument("--flash-files", type=Path)
    args = parser.parse_args()
    args.out.mkdir(exist_ok=True, parents=True)
    artifact = args.out / NAME
    if artifact.exists():
        raise FileExistsError("Use an empty output directory")
    with tempfile.TemporaryDirectory(dir=args.out) as temp:
        notices = Path(temp) / "notices.txt"
        subprocess.run([sys.executable, "-I", "-B", "-X", "utf8", ROOT / "scripts/release_notices.py", notices],
                       cwd=ROOT, check=True)
        candidate = Path(temp) / NAME
        package(args, notices, candidate)
        with zipfile.ZipFile(candidate) as z:
            if z.testzip() is not None or len(z.namelist()) != len(set(z.namelist())):
                raise ValueError("Archive verification failed")
        digest = hashlib.sha256(candidate.read_bytes()).hexdigest()
        candidate.rename(artifact)
        artifact.with_suffix(".zip.sha256").write_text(f"{digest}  {NAME}\n", encoding="ascii")
        print(NAME, digest)


if __name__ == "__main__":
    main()
