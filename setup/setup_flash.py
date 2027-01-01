"""Per-folder Windows x64 installer for Sonatina's local Flash worker."""
from pathlib import Path
import contextlib
import hashlib
import http.client
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
import zipfile

HERE = Path(__file__).resolve().parent
BASE = HERE.parent
LOCK = json.loads((HERE / "flash-lock.json").read_text("utf-8"))
ORIGIN = "https://huggingface.co/ACE-Music/ACE-Music-V1-Flash"
MODEL = BASE / "models" / "ace-music-v1-flash"
CACHE = HERE / "downloads"
RUNTIME = BASE / "acestep-runtime"


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def trusted_path(path):
    # Never follow a junction out of this installation.
    if path.resolve() != path or not path.is_relative_to(BASE):
        raise ValueError(f"Unexpected installation path: {path.name}")
    return path


def valid(path, spec):
    return (path.is_file() and path.stat().st_size == spec["size"]
            and sha(path) == spec["sha256"])


class SecureRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if not newurl.lower().startswith("https://"):
            raise ValueError("Non-HTTPS redirect refused")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def receive(url, part, total, opener):
    offset = part.stat().st_size if part.exists() else 0
    headers = {"User-Agent": "Sonatina-Desktop/0.1.4", "Accept-Encoding": "identity"}
    if offset:
        headers["Range"] = f"bytes={offset}-"
    with opener.open(urllib.request.Request(url, headers=headers), timeout=80) as r:
        if r.status == 200:
            offset = 0
        elif r.status != 206 or not r.headers.get("Content-Range", "").startswith(f"bytes {offset}-"):
            raise OSError("Unusable byte range")
        last = 0
        with part.open("ab" if offset else "wb") as stream:
            while chunk := r.read(1024 * 1024):
                offset += len(chunk)
                if offset > total:
                    raise OSError("Oversized download")
                stream.write(chunk)
                if total > 5_000_000 and time.monotonic() - last > 1:
                    print(f"\r  {offset/total:6.1%}   {offset/1e6:7.1f} / {total/1e6:.1f} MB", end="", flush=True)
                    last = time.monotonic()
    if total > 5_000_000:
        print()


def fetch(dest, spec, url, opener=None):
    if not url.startswith("https://"):
        raise ValueError("HTTPS required")
    trusted_path(dest)
    print(spec["file"], flush=True)
    if dest.exists():
        if valid(dest, spec):
            return
        raise ValueError(f"Unexpected file. Move it aside before retrying: {dest}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    part = trusted_path(dest.with_name(dest.name + ".sonatina-part"))
    if part.exists() and part.stat().st_nlink != 1:
        raise ValueError("Linked partial download refused")
    opener = opener or urllib.request.build_opener(SecureRedirect)
    for attempt in range(5):
        try:
            if not part.exists() or part.stat().st_size < spec["size"]:
                receive(url, part, spec["size"], opener)
            if part.stat().st_size >= spec["size"]:
                if valid(part, spec):
                    part.rename(dest)
                    return
                part.unlink()
                raise OSError("Checksum mismatch")
            raise OSError("Incomplete response")
        except (OSError, EOFError, http.client.HTTPException) as exc:
            if attempt == 4:
                raise
            print(f"Retry {attempt+1}/4 ({type(exc).__name__})", flush=True)
            time.sleep(2**attempt)


def unpack(wheel, target):
    # Only the Windows wheels listed in the lock are accepted. None needs
    # scripts or a general installer. Extract library files and notices.
    with zipfile.ZipFile(wheel) as archive:
        for record in archive.infolist():
            if record.is_dir():
                continue
            parts = record.filename.split("/")
            if any(not x or x in (".", "..") or "\\" in x or ":" in x for x in parts):
                raise ValueError("Unsafe wheel entry")
            if parts[0].endswith(".data"):
                if parts[1] not in ("purelib", "platlib"):
                    continue
                parts = parts[2:]
            p = trusted_path(target.joinpath(*parts))
            p.parent.mkdir(parents=True, exist_ok=True)
            with archive.open(record) as src, p.open("xb") as dst:
                shutil.copyfileobj(src, dst, 1024 * 1024)


def check_runtime(path, mode):
    code = ("import torch, tokenizers; print('PyTorch', torch.__version__, 'Tokenizers', tokenizers.__version__); "
            "print('CUDA available:',torch.cuda.is_available()); torch.ones(1).add_(1)")
    if mode != "cpu":
        code += "; torch.ones(1, device='cuda').add_(1); torch.cuda.synchronize()"
    subprocess.run([path / "python.exe", "-I", "-B", "-c", code], check=True, timeout=100)


def runtime(mode):
    trusted_path(RUNTIME)
    stamp = ".sonatina-runtime"
    edition = sha(HERE / "flash-lock.json") + " " + mode
    if RUNTIME.exists():
        marker = trusted_path(RUNTIME / stamp)
        if marker.is_file() and marker.read_text() == edition:
            check_runtime(RUNTIME, mode)
            return
        raise ValueError("Close Sonatina and move the existing acestep-runtime folder aside first.")
    wheels = LOCK["wheels"] + [LOCK["torch"][mode]]
    for spec in wheels:
        fetch(CACHE / spec["file"], spec, spec["url"])
    import tempfile
    with tempfile.TemporaryDirectory(prefix="flash-", dir=BASE) as folder:
        stage = Path(folder) / "runtime"
        shutil.copytree(trusted_path(HERE / "python"), stage)
        for spec in wheels:
            unpack(CACHE / spec["file"], stage / "packages")
        (stage / "python312._pth").write_text("python312.zip\n.\npackages\n", encoding="ascii")
        check_runtime(stage, mode)
        (stage / stamp).write_text(edition, encoding="ascii")
        stage.rename(RUNTIME)
    for spec in wheels:
        (CACHE / spec["file"]).unlink()


def install_model():
    origin = ORIGIN + "/resolve/" + LOCK["revision"] + "/"
    for entry in LOCK["model"]:
        fetch(MODEL / entry["file"], entry, origin + entry["file"])


def suggest():
    probe = Path(os.environ["SystemRoot"]) / "System32" / "nvidia-smi.exe"
    if probe.is_file():
        with contextlib.suppress(OSError, subprocess.SubprocessError, ValueError):
            text = subprocess.check_output([probe, "--query-gpu=driver_version", "--format=csv,noheader"],
                                           text=True, timeout=6)
            driver = int(text.split(".")[0])
            return "cu132" if driver >= 610 else "cu128" if driver >= 572 else "cpu"
    return "cpu"


def main():
    import msvcrt
    print("Sonatina Desktop   |   ACE Music   https://acemusic.ai")
    print("Local composition with your lyrics or instrumentals. Close Sonatina first.")
    print("Extract the entire archive to a short, writable folder on a local disk.")
    print("Downloads 8.59 GB of weights and configuration from Hugging Face,")
    print("plus 0.15 to 2.9 GB from PyPI and PyTorch. Allow 22 GB free on NTFS.")
    print("No system Python or admin rights required. Reopen this file to resume.")
    print("Read licenses/ACE-Music-LICENSE.txt (including section 5 and Exhibit A).")
    print(ORIGIN + "/blob/main/LICENSE")
    print("本地作曲支持手填歌词或纯音乐。请先关闭程序，预留 22 GB 可用空间。")
    print("请阅读模型许可协议及使用政策，确认同意后下载安装。中断后可再次运行。")
    if input("I agree / 同意请输入 YES > ").strip().upper() != "YES":
        return
    with trusted_path(HERE / "install.lock").open("a+b") as lock:
        msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
        default = suggest()
        print("cpu = CPU (slow) | cu128 = NVIDIA CUDA 12.8 | cu132 = NVIDIA CUDA 13.2")
        mode = input(f"Enter for suggested mode / 回车使用建议配置 [{default}] > ").strip().lower() or default
        if mode not in LOCK["torch"]:
            raise ValueError("Choose cpu, cu128 or cu132")
        if shutil.disk_usage(BASE).free < 22_000_000_000:
            print("Check available disk space. Existing verified files will be reused.")
        runtime(mode)
        install_model()
    print("Ready / 安装完成   Compose > Instrumental, or enter your own lyrics.")
    subprocess.Popen([BASE / "Sonatina.exe"], cwd=BASE)


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        sys.exit("Paused. Run Setup-Flash.cmd again to resume.")
    except Exception as error:
        sys.exit(f"Setup stopped: {error}\nCheck free space, network and driver. Retry or select cpu.")
