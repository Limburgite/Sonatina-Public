"""Sonatina's ACE Music v1 Flash worker: a description and lyrics in, a song out.

The app starts this as a separate process and talks to it in JSON lines on
stdin/stdout, the Sonatina composition protocol. Audio goes through files, never through the pipe. Logs
go to stderr.

This is Sonatina's own implementation of ACE Music v1 Flash inference, written
in plain PyTorch against the published weights. Three models run in
turn:

  1. the looped language model (Qwen3.5-2B with its core layers run twice)
     writes a plan, optionally an ABC score, then 25 music tokens a second;
  2. the 2B DiT turns the music tokens into audio latents, window by window;
  3. the spectral decoder and an inverse STFT give 48 kHz stereo.

It does not import or run any code that came with the model download or the
upstream repository. Weights are read from .safetensors files by a small
reader here (the format cannot carry code). It contains no network code and
only writes the files it is given.

ACE Music v1 Flash is licensed under the ACE Music v1 Flash Community License
Agreement, Copyright (c) 2026 TimeDomain, Inc. All Rights Reserved.
ACE Music: https://acemusic.ai

Run as:  python -I sonatina_acemusic.py --models <ace-music-v1-flash folder>
"""

import ctypes
import json
import math
import os
import queue
import re
import struct
import sys
import threading
import time

PROTOCOL = 1
VERSION = "1-flash"
SAMPLE_RATE = 48000
FRAME_RATE = 25
SAMPLES_PER_FRAME = 1920

# Language-model token ids (section 4.1), checked against the tokenizer at load.
EOS = 248044
IM_START = 248045
IM_END = 248046
THINK = 248068
THINK_END = 248069
MUSIC_FIRST = 248077
MUSIC_COUNT = 32768
MUSIC_LAST = MUSIC_FIRST + MUSIC_COUNT - 1
TEXT_LIMIT = EOS  # the score may only use ids below this
STAGE_LIMIT = {"plan": MUSIC_FIRST, "abc": TEXT_LIMIT}  # ids a text stage may write are below these
STOPS = (EOS, IM_END)
PLAN_STOPS = (EOS, IM_END, THINK_END)
CONTEXT = 24576
MAX_DURATION = 600.0
MIN_AUTO_DURATION = 30.0
RETRY_SEED_STRIDE = 1_000_003
PLAN_ATTEMPTS = 5
PLAN_LIMIT = 1024
SCORE_LIMIT = 8192
PLAN_FIELDS = ("bpm", "caption", "duration", "keyscale", "language", "timesignature")
SYSTEM_PROMPT = "# Instruction\nGenerate audio semantic tokens based on the given conditions:\n\n"
# Per-stage sampling as released (section 5.4).
SAMPLING = {
    "plan": {"temperature": 1.0, "top_k": 30, "top_p": 0.9, "penalty": 1.0, "window": 0},
    "abc": {"temperature": 0.7, "top_k": 30, "top_p": 0.9, "penalty": 1.005, "window": 100},
    "music": {"temperature": 1.0, "top_k": 100, "top_p": 0.95, "penalty": 1.2, "window": 50},
}
# Streaming windows of the DiT (section 10.1).
WINDOW_CONTEXT = 256
WINDOW_HOP = 512
WINDOW_FRAMES = WINDOW_CONTEXT + WINDOW_HOP
REDO = 16
DIT_STEPS = 15  # solver intervals; AB3 makes 16 network evaluations of them
# The DiT's language line (section 7.2): the languages it was trained with.
DIT_LANGUAGES = (
    "en", "es", "pt", "ja", "fr", "ru", "ko", "de", "it", "tr", "id", "pl", "th", "hi", "sv", "vi", "ar",
    "he", "nl", "zh", "nb", "uk", "el", "tl", "fi", "hu", "cs", "hr", "da", "ca", "ro", "ms", "fa", "sr",
    "pa", "bn", "af", "ta", "az", "sk", "sw", "zu", "lv", "te", "bg", "lt", "kk", "is", "ur", "la",
)
# Language-model folders by precision, best first.
PRECISIONS = (("bf16", "lm"), ("fp8", "lm-fp8"), ("int4", "lm-int4"))

torch = None
F = None
# Activation and Linear-weight types: the model's own bf16 on GPUs that have
# it; float32 activations with fp16 weights on older GPUs (the fp16 tiers,
# see `half_linear`). Set once per worker, before any model loads.
ACT = None
WDT = None


def import_torch():
    global torch, F, ACT, WDT
    import torch as _torch
    import torch.nn.functional as _F

    torch, F = _torch, _F
    ACT = WDT = torch.bfloat16


def use_half(on):
    """Switch to the fp16 tier's types (or back to bf16)."""
    global ACT, WDT
    ACT, WDT = (torch.float32, torch.float16) if on else (torch.bfloat16, torch.bfloat16)


def kv_dtype():
    """The attention cache's type: bf16, or fp16 on the fp16 tiers (keys are
    normed and values are projections of normed rows, well inside fp16)."""
    return torch.bfloat16 if ACT is torch.bfloat16 else torch.float16


def act_to():
    """`to` for reading a bf16 tensor that is not a Linear weight."""
    return None if ACT is torch.bfloat16 else ACT


def weight_to():
    """`to` for reading a bf16 Linear weight."""
    return None if WDT is torch.bfloat16 else WDT


def log(text):
    print(text, file=sys.stderr, flush=True)


class Cancelled(Exception):
    pass


class ModelError(Exception):
    """A model file is missing, damaged or not the one this code was written for."""


# ---------------------------------------------------------------- host memory and the driver
#
# Plain ctypes, no PyTorch and no CUDA context: what the machine has is read
# before anything loads (BRIEF 2026-12-13, "load what is needed").


class _MemoryStatus(ctypes.Structure):
    _fields_ = [("length", ctypes.c_ulong), ("load", ctypes.c_ulong), ("total", ctypes.c_ulonglong), ("available", ctypes.c_ulonglong),
                ("page_total", ctypes.c_ulonglong), ("page_available", ctypes.c_ulonglong), ("virtual_total", ctypes.c_ulonglong),
                ("virtual_available", ctypes.c_ulonglong), ("extended", ctypes.c_ulonglong)]


class _ProcessMemory(ctypes.Structure):
    _fields_ = [("cb", ctypes.c_ulong), ("faults", ctypes.c_ulong), ("peak_working_set", ctypes.c_size_t), ("working_set", ctypes.c_size_t),
                ("peak_paged_pool", ctypes.c_size_t), ("paged_pool", ctypes.c_size_t), ("peak_nonpaged_pool", ctypes.c_size_t),
                ("nonpaged_pool", ctypes.c_size_t), ("pagefile", ctypes.c_size_t), ("peak_pagefile", ctypes.c_size_t), ("private", ctypes.c_size_t)]


def host_memory():
    """(total, available, commit available) host memory in bytes: physical
    memory, what of it is free or only caches files, and on Windows what
    more the system can commit (page-locked memory counts against both);
    commit 0 where unknown, (0, 0, 0) where nothing is known."""
    if os.name != "nt":
        try:
            pages, size = os.sysconf("SC_PHYS_PAGES"), os.sysconf("SC_PAGE_SIZE")
            free = os.sysconf("SC_AVPHYS_PAGES")
            return pages * size, free * size, 0
        except (ValueError, OSError, AttributeError):
            return 0, 0, 0
    status = _MemoryStatus()
    status.length = ctypes.sizeof(_MemoryStatus)
    if not ctypes.windll.kernel32.GlobalMemoryStatusEx(ctypes.byref(status)):
        return 0, 0, 0
    return int(status.total), int(status.available), int(status.page_available)


def process_memory(pid=None):
    """A process's memory in bytes (this one when `pid` is None):
    {"working_set", "peak_working_set", "private", "peak_private"}; {} where
    unknown. Page-locked weight copies count in the working set."""
    if os.name != "nt":
        return {}
    kernel = ctypes.windll.kernel32
    kernel.OpenProcess.restype = ctypes.c_void_p
    kernel.GetCurrentProcess.restype = ctypes.c_void_p
    handle = kernel.GetCurrentProcess() if pid is None else kernel.OpenProcess(0x1000 | 0x0010, False, int(pid))
    if not handle:
        return {}
    try:
        counters = _ProcessMemory()
        counters.cb = ctypes.sizeof(_ProcessMemory)
        if not kernel.K32GetProcessMemoryInfo(ctypes.c_void_p(handle), ctypes.byref(counters), counters.cb):
            return {}
        return {"working_set": int(counters.working_set), "peak_working_set": int(counters.peak_working_set),
                "private": int(counters.private), "peak_private": int(counters.peak_pagefile)}
    finally:
        if pid is not None:
            kernel.CloseHandle(ctypes.c_void_p(handle))


class _NvmlMemory(ctypes.Structure):
    _fields_ = [("total", ctypes.c_ulonglong), ("free", ctypes.c_ulonglong), ("used", ctypes.c_ulonglong)]


def nvml_gpus():
    """The NVIDIA GPUs as the driver's management library sees them
    (nvml.dll, installed with every NVIDIA driver): without PyTorch and
    without a CUDA context, so nothing is loaded to find out what the card
    can do. [{"index", "uuid", "name", "total", "free", "cc"}], memory in
    bytes; [] without an NVIDIA driver. Starting the library takes up to a
    few seconds on Windows, so the worker asks while PyTorch is imported
    (`GpuProbe`)."""
    try:
        if os.name == "nt":
            lib = ctypes.WinDLL(os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32", "nvml.dll"))
        else:
            lib = ctypes.CDLL("libnvidia-ml.so.1")
        if lib.nvmlInit_v2() != 0:
            return []
    except (OSError, AttributeError):
        return []
    out = []
    try:
        count = ctypes.c_uint()
        if lib.nvmlDeviceGetCount_v2(ctypes.byref(count)) != 0:
            return []
        for i in range(count.value):
            handle = ctypes.c_void_p()
            if lib.nvmlDeviceGetHandleByIndex_v2(ctypes.c_uint(i), ctypes.byref(handle)) != 0:
                continue
            name = ctypes.create_string_buffer(96)
            uuid = ctypes.create_string_buffer(96)
            memory = _NvmlMemory()
            major, minor = ctypes.c_int(), ctypes.c_int()
            if lib.nvmlDeviceGetMemoryInfo(handle, ctypes.byref(memory)) != 0:
                continue
            lib.nvmlDeviceGetName(handle, name, ctypes.c_uint(96))
            lib.nvmlDeviceGetUUID(handle, uuid, ctypes.c_uint(96))
            if lib.nvmlDeviceGetCudaComputeCapability(handle, ctypes.byref(major), ctypes.byref(minor)) != 0:
                major.value, minor.value = 0, 0
            out.append({"index": i, "uuid": uuid.value.decode("ascii", "replace"), "name": name.value.decode("utf-8", "replace"),
                        "total": int(memory.total), "free": int(memory.free), "cc": (major.value, minor.value)})
    except (OSError, AttributeError):
        return out
    finally:
        try:
            lib.nvmlShutdown()
        except (OSError, AttributeError):
            pass
    return out


class GpuProbe:
    """`nvml_gpus` on a thread, started when the app says hello so that it
    overlaps PyTorch's import."""

    def __init__(self):
        self.devices = []
        self.thread = threading.Thread(target=self.run, name="gpu-probe", daemon=True)
        self.thread.start()

    def run(self):
        try:
            self.devices = nvml_gpus()
        except Exception as e:  # a broken driver library: PyTorch is asked instead
            log(f"NVML: {type(e).__name__}: {e}")
            self.devices = []

    def result(self):
        self.thread.join(timeout=20)
        return list(self.devices)


# ---------------------------------------------------------------- weights


class SafeTensors:
    """A .safetensors file: a little-endian u64 header length, a JSON header
    naming each tensor's type, shape and byte range, then the raw bytes.

    Tensors are read one at a time with ordinary file reads at 64-bit offsets,
    so files above 4 GiB work on Windows and nothing is mapped (section 14).
    Every read states the shape and type it expects and fails loudly on any
    other; `unused` lists what was never read, so a loader can prove that it
    consumed the whole file."""

    TYPES = {"BF16": "bfloat16", "F16": "float16", "F32": "float32", "I32": "int32", "I64": "int64", "F8_E4M3": "float8_e4m3fn"}
    SIZES = {"BF16": 2, "F16": 2, "F32": 4, "I32": 4, "I64": 8, "F8_E4M3": 1}

    def __init__(self, path):
        self.path = path
        try:
            self.file = open(path, "rb")
        except OSError as e:
            raise ModelError(f"cannot open {path}: {e}") from e
        size = os.fstat(self.file.fileno()).st_size
        head = self.file.read(8)
        if len(head) != 8:
            raise ModelError(f"{path}: not a safetensors file")
        length = struct.unpack("<Q", head)[0]
        if length > min(size - 8, 100_000_000):
            raise ModelError(f"{path}: not a safetensors file")
        header = json.loads(self.file.read(length))
        header.pop("__metadata__", None)
        self.base = 8 + length
        for name, info in header.items():
            kind = info.get("dtype")
            if kind not in self.TYPES:
                raise ModelError(f"{path}: {name} has an unsupported type {kind}")
            begin, end = info["data_offsets"]
            count = 1
            for d in info["shape"]:
                count *= int(d)
            if end - begin != count * self.SIZES[kind] or self.base + end > size or begin < 0:
                raise ModelError(f"{path}: {name} has an inconsistent byte range")
        self.header = header
        self.used = set()
        # A background thread may read one model while the song reads another
        # from the same file (the DiT file holds the text towers too).
        self.lock = threading.Lock()

    def keys(self):
        return list(self.header.keys())

    def has(self, name):
        return name in self.header

    def info(self, name):
        if name not in self.header:
            raise ModelError(f"{os.path.basename(self.path)}: tensor {name} is missing")
        return self.header[name]

    def _check(self, name, shape, dtype):
        info = self.info(name)
        if shape is not None and tuple(info["shape"]) != tuple(shape):
            raise ModelError(f"{os.path.basename(self.path)}: {name} is {tuple(info['shape'])}, expected {tuple(shape)}")
        if dtype is not None and info["dtype"] != dtype:
            raise ModelError(f"{os.path.basename(self.path)}: {name} is {info['dtype']}, expected {dtype}")
        return info

    def get(self, name, shape=None, dtype=None, device="cpu", to=None):
        """The tensor `name`, which must have `shape` and safetensors type
        `dtype` when they are given; on `device`, converted to `to`."""
        info = self._check(name, shape, dtype)
        kind = getattr(torch, self.TYPES[info["dtype"]])
        if isinstance(device, HostCopy) and to in (None, kind):
            # Straight from the file into page-locked memory, no extra copy.
            t = device.alloc(info["shape"], kind)
            self._read(name, info, t)
            return t
        begin, end = info["data_offsets"]
        raw = bytearray(end - begin)
        self._read(name, info, raw)
        if raw:
            t = torch.frombuffer(raw, dtype=torch.uint8).view(kind).reshape(info["shape"])
        else:
            t = torch.empty(info["shape"], dtype=kind)
        if isinstance(device, HostCopy):
            return device.place(t.to(to))
        if device != "cpu" or to is not None:
            t = t.to(device=device, dtype=to or kind)
        return t

    def _read(self, name, info, out):
        """The tensor's bytes into `out` (a bytearray or a contiguous CPU tensor)."""
        begin, end = info["data_offsets"]
        if end == begin:
            self.used.add(name)
            return
        if isinstance(out, (bytearray, memoryview)):
            view = memoryview(out).cast("B")
        else:
            view = memoryview((ctypes.c_char * (end - begin)).from_address(out.data_ptr())).cast("B")
        with self.lock:
            self.file.seek(self.base + begin)
            done = 0
            while done < end - begin:
                n = self.file.readinto(view[done:])
                if not n:
                    raise ModelError(f"{self.path}: file ends inside {name}")
                done += n
        self.used.add(name)

    def rows(self, name, ids, shape=None, dtype=None):
        """Selected rows of a 2-D table, read from the file without loading
        the rest (the DiT's text tables are 485 MiB each, a song uses a few
        hundred rows)."""
        info = self._check(name, shape, dtype)
        rows, width = info["shape"]
        step = width * self.SIZES[info["dtype"]]
        begin = info["data_offsets"][0]
        out = bytearray(step * len(ids))
        with self.lock:
            for i, r in enumerate(ids):
                if not 0 <= r < rows:
                    raise ValueError(f"row {r} outside {name}")
                self.file.seek(self.base + begin + r * step)
                out[i * step:(i + 1) * step] = self.file.read(step)
        self.used.add(name)
        kind = getattr(torch, self.TYPES[info["dtype"]])
        return torch.frombuffer(out, dtype=torch.uint8).view(kind).reshape(len(ids), width)

    def unused(self):
        return [k for k in self.header if k not in self.used]

    def require_all_used(self, skip=()):
        left = [k for k in self.unused() if not k.startswith(tuple(skip))]
        if left:
            raise ModelError(f"{os.path.basename(self.path)}: {len(left)} tensors were not used, for example {left[:3]}")

    def close(self):
        self.file.close()


# ---------------------------------------------------------------- weights between uses


class HostCopy:
    """A model's tensors in page-locked host memory, packed into a few large
    buffers, so that the model can leave the card between uses and come back
    in a fraction of a second instead of being read from its file again
    (28 GB/s from page-locked memory on the RTX 5070
    Laptop, 4-11 GB/s from ordinary memory, against seconds from the file).

    The buffers are ordinary memory locked with cudaHostRegister: PyTorch's
    pinned allocator would round each one up to a power of two. When
    locking fails (too much locked memory) a buffer stays ordinary memory:
    slower to upload, still correct. `release` unlocks and frees them."""

    ALIGN = 256

    def __init__(self, expect=0, pin=True):
        self.chunks = []  # [uint8 tensor, bytes used, locked]
        self.expect = int(expect)
        self.pin = bool(pin) and torch is not None and torch.cuda.is_available()
        self.nbytes = 0
        self.uploaded = False  # copies to the card were queued from the buffers

    def _take(self, n):
        n = int(n)
        if not self.chunks or self.chunks[-1][1] + n > self.chunks[-1][0].numel():
            # One buffer for the expected size (plus room for alignment),
            # then 128 MiB buffers for anything beyond it.
            size = max(n, (self.expect - self.nbytes + (4 << 20)) if self.expect > self.nbytes else (128 << 20))
            buf = torch.empty(size, dtype=torch.uint8)
            locked = False
            if self.pin:
                locked = int(torch.cuda.cudart().cudaHostRegister(buf.data_ptr(), size, 0)) == 0
            self.chunks.append([buf, 0, locked])
        chunk = self.chunks[-1]
        at = chunk[1]
        chunk[1] = (at + n + self.ALIGN - 1) // self.ALIGN * self.ALIGN
        self.nbytes += n
        return chunk[0][at: at + n]

    def alloc(self, shape, dtype):
        count = 1
        for d in shape:
            count *= int(d)
        size = count * torch.empty((), dtype=dtype).element_size()
        return self._take(size).view(dtype).view(tuple(shape))

    def place(self, t):
        """A copy of `t` (on any device) in the buffers."""
        out = self.alloc(t.shape, t.dtype)
        out.copy_(t)
        return out

    def locked(self):
        return bool(self.chunks) and all(c[2] for c in self.chunks)

    def upload(self, tree, device):
        """`tree` (whose tensors are views of the buffers) on `device`, as
        views of one device buffer per host buffer."""
        mapping = {}
        for buf, used, locked in self.chunks:
            if used:
                d = torch.empty(used, dtype=torch.uint8, device=device)
                d.copy_(buf[:used], non_blocking=locked)
                mapping[buf.data_ptr()] = d
                self.uploaded = self.uploaded or locked

        def move(t):
            base = t.untyped_storage().data_ptr()
            d = mapping.get(base)
            if d is None:
                return t.to(device)
            at = t.data_ptr() - base
            return d[at: at + t.numel() * t.element_size()].view(t.dtype).view(t.shape)

        return map_tree(tree, move)

    def release(self):
        if self.pin and any(c[2] for c in self.chunks):
            if self.uploaded:
                torch.cuda.synchronize()  # no copy may still read a buffer
            for buf, used, locked in self.chunks:
                if locked:
                    torch.cuda.cudart().cudaHostUnregister(buf.data_ptr())
        self.chunks = []
        self.nbytes = 0
        self.uploaded = False


def map_tree(x, fn):
    """`x` (dicts, lists, tuples, quantized linears, tensors, other values)
    with every tensor replaced by fn(tensor)."""
    if torch is not None and isinstance(x, torch.Tensor):
        return fn(x)
    if isinstance(x, (Int4Linear, Int8Linear)):
        return x.mapped(fn)
    if isinstance(x, dict):
        return {k: map_tree(v, fn) for k, v in x.items()}
    if isinstance(x, list):
        return [map_tree(v, fn) for v in x]
    if isinstance(x, tuple):
        return tuple(map_tree(v, fn) for v in x)
    return x


def tree_bytes(x):
    total = [0]

    def count(t):
        total[0] += t.numel() * t.element_size()
        return t

    map_tree(x, count)
    return total[0]


class Movable:
    """A model whose weights (the attributes named in WEIGHTS) can be moved
    between the card and a host copy as one tree."""

    WEIGHTS = ()

    def weights(self):
        return {k: getattr(self, k) for k in self.WEIGHTS}

    def set_weights(self, tree):
        for k, v in tree.items():
            setattr(self, k, v)
        self.moved()

    def moved(self):
        """Drop what was derived from the weights on the old device."""


def put(t, where):
    """`t` placed on a device, or into a HostCopy."""
    return where.place(t) if isinstance(where, HostCopy) else t.to(where)


# ---------------------------------------------------------------- tokenizers


def load_lm_tokenizer(folder):
    """The language model's tokenizer with the pre-tokenizer pattern from its
    tokenizer_config.json (`pretokenize_regex`), which also keeps combining
    marks inside words, as the Transformers class it was trained with does
    (section 4.1)."""
    from tokenizers import Tokenizer

    raw = json.load(open(os.path.join(folder, "tokenizer.json"), encoding="utf-8"))
    config = json.load(open(os.path.join(folder, "tokenizer_config.json"), encoding="utf-8"))
    pattern = config.get("pretokenize_regex")
    pre = raw.get("pre_tokenizer") or {}
    splits = [p for p in pre.get("pretokenizers", []) if p.get("type") == "Split"]
    if not pattern or len(splits) != 1:
        raise ModelError("the language model's tokenizer is not the expected Qwen3.5 tokenizer")
    splits[0]["pattern"] = {"Regex": pattern}
    tok = Tokenizer.from_str(json.dumps(raw))
    check_lm_tokenizer(tok)
    return tok


def check_lm_tokenizer(tok):
    """The ids this code relies on (section 4.1); a different tokenizer would
    give a model that writes nonsense, so it is refused."""
    expect = {"<|endoftext|>": EOS, "<|im_start|>": IM_START, "<|im_end|>": IM_END, "<think>": THINK, "</think>": THINK_END}
    for raw in (0, 1, 17, 1024, 32767):
        expect[f"<|{raw:05d}|>"] = MUSIC_FIRST + raw
    for text, want in expect.items():
        if tok.token_to_id(text) != want or tok.encode(text, add_special_tokens=False).ids != [want]:
            raise ModelError(f"the language model's tokenizer maps {text} to {tok.token_to_id(text)}, expected {want}")


def load_dit_tokenizer(folder):
    from tokenizers import Tokenizer

    tok = Tokenizer.from_file(os.path.join(folder, "tokenizer.json"))
    if tok.token_to_id("<|endoftext|>") != EOS:
        raise ModelError("the DiT tokenizer is not the expected Qwen3.5 tokenizer")
    return tok


# ---------------------------------------------------------------- Qwen3.5 layers
#
# One layer is `h += mixer(norm(h)); h += mlp(norm(h))`, the mixer being a
# gated full attention (every fourth layer) or a Gated DeltaNet (section 6.2).
# The residual stream is bf16; norms, the DeltaNet rule and its state are
# float32. Layers are dicts of tensors (see `layer_weights`).

HEADS, KV_HEADS, HEAD_DIM, ROPE_DIM, ROPE_THETA = 8, 2, 256, 64, 10_000_000.0
GDN_HEADS, GDN_DIM, CONV = 16, 128, 4
EPS = 1e-6


def norm1p(x, w):
    """Qwen3.5's zero-centred RMS norm: float32 `x / rms(x) * (1 + w)`."""
    x32 = x.float()
    y = x32 * torch.rsqrt(x32.pow(2).mean(-1, keepdim=True) + EPS)
    return (y * (1.0 + w.float())).to(x.dtype)


def gated_norm(o, z, w):
    """The DeltaNet output norm: plain weight, then a SiLU gate from `z`."""
    o32 = o.float()
    y = (o32 * torch.rsqrt(o32.pow(2).mean(-1, keepdim=True) + EPS)).to(o.dtype)
    return ((w * y) * F.silu(z.float())).to(o.dtype)


def l2norm(x):
    return x * torch.rsqrt((x * x).sum(-1, keepdim=True) + EPS)


def rope_tables(positions, dtype=None):
    """cos and sin for rotary positions (first 64 of the 256 head dims,
    theta 1e7). Computed in float32, stored in bf16 like the reference."""
    inv = 1.0 / (ROPE_THETA ** (torch.arange(0, ROPE_DIM, 2, device=positions.device, dtype=torch.int64).float() / ROPE_DIM))
    freqs = positions.float()[:, None] * inv[None, :]
    emb = torch.cat([freqs, freqs], dim=-1)
    dtype = dtype or ACT
    return emb.cos().to(dtype), emb.sin().to(dtype)


def apply_rope(x, cos, sin):
    """x [L, heads, 256]; rotates the first 64 dims (rotate-half on 32+32)."""
    rot, rest = x[..., :ROPE_DIM], x[..., ROPE_DIM:]
    c, s = cos[:, None, :], sin[:, None, :]
    half = ROPE_DIM // 2
    turned = torch.cat([-rot[..., half:], rot[..., :half]], dim=-1)
    return torch.cat([rot * c + turned * s, rest], dim=-1)


# Only one song is rendered per worker. Language planning, attention,
# decoder and the CUDA execution path never go through this backend.
_VK = None

def configure_vulkan(composer, args):
    global _VK
    if composer.device != "cpu" or "--vulkan-root" not in args or os.environ.get("AMS_FLASH_TIER") == "cpu":
        return
    from pathlib import Path
    import runpy
    root = Path(args[args.index("--vulkan-root")+1])
    if not root.is_absolute() or (root / "disable-vulkan.txt").exists():
        return
    engine = None
    try:
        # Keep CPU and Vulkan calibration on the same thread budget.
        torch.set_num_threads(max(1, min(8, (os.cpu_count() or 4) // 2)))
        plugin = "workers/acemusic/vulkan_linear.py" if "--dev-vulkan" in args else "workers/vulkan_linear.py"
        code = runpy.run_path(str(root / plugin))
        engine = code["VulkanLinear"](root / "tools/qwen3-asr/runtime", log)
        # Leave headroom for the DiT and decoder, especially on UMA.
        if host_memory()[0]:
            engine.limit = min(engine.limit, max(0, host_room() - (6 << 30)))
            if engine.limit < 256 << 20:
                raise MemoryError("insufficient host headroom for Vulkan")
        fast = engine.calibrate(torch)
        if "--measure-vulkan" not in args:
            engine.fast = fast
        if not any(engine.fast):
            engine.close()
            log("CPU selected after Vulkan comparison")
            return
        _VK = engine
        composer.tier.update(name="vulkan", gpu=engine.name, reason="Vulkan + CPU")
    except Exception as exc:
        log(f"Vulkan unavailable, staying on CPU: {exc}")
        if engine is not None:
            engine.close()

def linear(x, w, b=None):
    """x @ w^T (+ b) for a layer weight: a bf16 tensor, an `Int4Linear`, an
    `Int8Linear`, or an fp16 tensor on GPUs without bf16 (`half_linear`)."""
    if isinstance(w, (Int4Linear, Int8Linear)):
        y = w(x)
        return y if b is None else y + b
    if w.dtype == torch.float16 and x.dtype == torch.float32:
        return half_linear(x, w, b)
    if _VK is not None and _VK.active:
        try:
            result = _VK.apply(x, w, b)
            if result is not None:
                return result
        except Exception as exc:
            _VK.clear()
            _VK.fast = (False, False)
            log(f"Vulkan stopped, remaining layers use CPU: {exc}")
    return F.linear(x, w, b)


def half_linear(x, w, b=None):
    """x @ w^T for an fp16 weight with float32 activations: the fp16 tier,
    for GPUs without bf16 (compute capability below 8.0).

    The model was trained in bf16, whose range is float32's; fp16 ends at
    65504, which the residual stream and the MLP's inner products can pass.
    So activations stay float32 and only the products run in fp16: each row
    of x is scaled by a power of two (exact, only the exponent changes) so
    that its largest value lies in (2^13, 2^14], rounded to fp16, multiplied
    with float32 accumulation and a float32 result, and the scale is undone.
    Nothing can overflow, tiny rows do not fall into fp16's subnormals, and
    every value keeps fp16's 11 significant bits (bf16 has 8)."""
    shape = x.shape
    x2 = x.reshape(-1, shape[-1]).float()
    big = x2.abs().amax(-1, keepdim=True)
    scale = torch.exp2(torch.ceil(torch.log2(big.clamp_min(1e-30) / 16384.0)))
    half = (x2 / scale).half()
    if half.device.type == "cpu":  # the CPU has no fp16 matmul with a float32 result
        y = half.float() @ w.float().t()
    else:
        y = torch.mm(half, w.t(), out_dtype=torch.float32)
    y = y * scale
    if b is not None:
        y = y + b.float()
    return y.reshape(*shape[:-1], w.shape[0])


def mlp(w, x):
    return linear(F.silu(linear(x, w["gate"])) * linear(x, w["up"]), w["down"])


def sdpa(q, k, v, causal=False, mask=None):
    """q [Lq, Hq, D], k/v [Lk, Hk, D] -> [Lq, Hq, D], grouped heads."""
    out = F.scaled_dot_product_attention(
        q.transpose(0, 1)[None], k.transpose(0, 1)[None], v.transpose(0, 1)[None],
        attn_mask=mask, is_causal=causal, enable_gqa=q.shape[1] != k.shape[1],
    )
    return out[0].transpose(0, 1)


def attention_qkv(w, x, cos, sin):
    """Projected, normed and rotated query, key and value, plus the output gate."""
    n = x.shape[0]
    both = linear(x, w["q"]).view(n, HEADS, 2 * HEAD_DIM)
    q, gate = both[..., :HEAD_DIM], both[..., HEAD_DIM:]
    q = apply_rope(norm1p(q, w["q_norm"]), cos, sin)
    k = apply_rope(norm1p(linear(x, w["k"]).view(n, KV_HEADS, HEAD_DIM), w["k_norm"]), cos, sin)
    v = linear(x, w["v"]).view(n, KV_HEADS, HEAD_DIM)
    return q, k, v, gate.reshape(n, HEADS * HEAD_DIM)


def attention_out(w, o, gate):
    n = o.shape[0]
    return linear(o.reshape(n, HEADS * HEAD_DIM) * torch.sigmoid(gate), w["o"])


def gdn_inputs(w, x, conv_out):
    """Split the convolved q|k|v and compute the gates of a DeltaNet step."""
    n = x.shape[0]
    width = GDN_HEADS * GDN_DIM
    q, k, v = conv_out[:, :width], conv_out[:, width:2 * width], conv_out[:, 2 * width:]
    z = linear(x, w["z"]).view(n, GDN_HEADS, GDN_DIM)
    beta = torch.sigmoid(linear(x, w["b"])).float()
    g = -torch.exp(w["A_log"].float()) * F.softplus(linear(x, w["a"]).float() + w["dt_bias"].float())
    qf = l2norm(q.reshape(n, GDN_HEADS, GDN_DIM).float()) * (GDN_DIM ** -0.5)
    kf = l2norm(k.reshape(n, GDN_HEADS, GDN_DIM).float())
    vf = v.reshape(n, GDN_HEADS, GDN_DIM).float()
    return qf, kf, vf, g, beta, z, q.reshape(n, GDN_HEADS, GDN_DIM)


def gdn_chunked(q, k, v, g, beta, state=None, chunk=64):
    """The gated delta rule over a whole sequence, computed chunk by chunk
    (the algebra of Transformers' torch_chunk_gated_delta_rule, with the
    in-chunk triangular system solved by `solve_triangular`). All float32.

    q, k [L, H, Dk] (q already scaled), v [L, H, Dv], g, beta [L, H];
    state [H, Dk, Dv] or None for zeros. Returns (out [L, H, Dv], state).
    Equal to the step-by-step rule (`gdn_recurrent`) up to rounding."""
    n, heads, dk = k.shape
    dv = v.shape[-1]
    pad = (-n) % chunk
    # Padding at the end with g = 0 and beta = 0 leaves the state unchanged.
    q, k, v = (F.pad(t.transpose(0, 1), (0, 0, 0, pad)) for t in (q, k, v))
    g, beta = (F.pad(t.transpose(0, 1), (0, pad)) for t in (g, beta))
    m = (n + pad) // chunk
    q, k, v = (t.reshape(heads, m, chunk, t.shape[-1]) for t in (q, k, v))
    g, beta = g.reshape(heads, m, chunk), beta.reshape(heads, m, chunk)
    k_beta = k * beta[..., None]
    v_beta = v * beta[..., None]
    G = g.cumsum(-1)
    lower = torch.ones(chunk, chunk, dtype=torch.bool, device=q.device).tril()
    decay = torch.exp((G[..., :, None] - G[..., None, :]).masked_fill(~lower, -math.inf))
    strict = (k_beta @ k.transpose(-1, -2)) * decay
    strict = strict.masked_fill(~lower.tril(-1), 0.0)  # strictly lower part
    # (I + strict) x = rhs, by forward substitution; the unit diagonal is implied.
    rhs = torch.cat([v_beta, k_beta * torch.exp(G)[..., None]], dim=-1)
    solved = torch.linalg.solve_triangular(strict, rhs, upper=False, unitriangular=True)
    u, wk = solved[..., :dv], solved[..., dv:]
    inner = (q @ k.transpose(-1, -2)) * decay  # causal, diagonal included
    S = torch.zeros(heads, dk, dv, dtype=torch.float32, device=q.device) if state is None else state.float().clone()
    out = torch.empty(heads, m, chunk, dv, dtype=torch.float32, device=q.device)
    for i in range(m):
        new = u[:, i] - wk[:, i] @ S
        out[:, i] = (q[:, i] * torch.exp(G[:, i])[..., None]) @ S + inner[:, i] @ new
        last = G[:, i, -1]
        S = S * torch.exp(last)[:, None, None] + (k[:, i] * torch.exp(last[:, None] - G[:, i])[..., None]).transpose(-1, -2) @ new
    out = out.reshape(heads, m * chunk, dv)[:, :n].transpose(0, 1)
    return out, S


def gdn_recurrent(q, k, v, g, beta, S):
    """The gated delta rule one token at a time, updating S [H, Dk, Dv]
    float32 in place (section 6.2):  S *= exp(g); S += k (x) (v - S^T k) beta;
    o = S^T q."""
    outs = []
    for t in range(q.shape[0]):
        S.mul_(torch.exp(g[t])[:, None, None])
        kv = torch.bmm(k[t].unsqueeze(1), S).squeeze(1)
        delta = (v[t] - kv) * beta[t][:, None]
        S.add_(k[t][:, :, None] * delta[:, None, :])
        outs.append(torch.bmm(q[t].unsqueeze(1), S).squeeze(1))
    return torch.stack(outs)


def gdn_sequence(w, x, want_state=False):
    """A DeltaNet mixer over a whole sequence `x` [L, D] (scan order), from a
    zero state. Returns (out, query before its norm, state, conv tail)."""
    n = x.shape[0]
    qkv = linear(x, w["qkv"])
    conv = F.silu(F.conv1d(qkv.t()[None], w["conv"], padding=CONV - 1, groups=qkv.shape[1])[0, :, :n]).t()
    q, k, v, g, beta, z, query = gdn_inputs(w, x, conv)
    o, S = gdn_chunked(q, k, v, g, beta)
    o = gated_norm(o.to(x.dtype), z, w["norm"])
    out = linear(o.reshape(n, -1), w["out"])
    if not want_state:
        return out, query, None, None
    tail = qkv[-(CONV - 1):].t()
    if n < CONV - 1:
        tail = F.pad(tail, (CONV - 1 - n, 0))
    return out, query, S, tail.contiguous()


def layer_sequence(w, h, cos, sin, causal, reverse=False, audio_start=None, cache=None):
    """One layer over a whole sequence. `reverse` scans the DeltaNet from the
    end (the DiT's odd layers); `audio_start` turns on the refiner of layers
    that carry one; `cache` (a dict) receives the attention keys and values
    or the DeltaNet state and conv tail for decoding on."""
    x = norm1p(h, w["in_norm"])
    if w["kind"] == "attn":
        q, k, v, gate = attention_qkv(w, x, cos, sin)
        mixed = attention_out(w, sdpa(q, k, v, causal=causal), gate)
        query = q
        if cache is not None:
            cache["k"], cache["v"] = k, v
    else:
        scan = x.flip(0) if reverse else x
        mixed, query, S, tail = gdn_sequence(w, scan, want_state=cache is not None)
        if reverse:
            mixed, query = mixed.flip(0), query.flip(0)
        if cache is not None:
            cache["state"], cache["conv"] = S, tail
    if "rkey" in w and audio_start is not None:
        # The refiner (section 8): audio rows read 16 learned rows with the
        # mixer's own query, added before the residual.
        heads, width = query.shape[1], query.shape[2]
        keys = w["rkey"].view(16, heads, width)
        values = w["rvalue"].view(16, heads, width)
        update = sdpa(query[audio_start:].contiguous(), keys, values).reshape(-1, heads * width)
        mixed = torch.cat([mixed[:audio_start], mixed[audio_start:] + (w["rscale"] * update).to(mixed.dtype)])
    h = h + mixed
    return h + mlp(w, norm1p(h, w["post_norm"]))


def layer_weights(st, prefix, kind, hidden, mlp_width, device, refiner=False, linear=None):
    """Read one layer's tensors from `st` (names under `prefix`), checking
    every shape. `linear(name, out, in)` reads a Linear weight; by default a
    plain bf16 tensor."""
    def get(name, shape, dtype="BF16"):
        return st.get(prefix + name, shape, dtype, device, act_to() if dtype == "BF16" else None)

    if linear is None:
        lin = lambda name, o, i: st.get(prefix + name + ".weight", (o, i), "BF16", device, weight_to())
    else:
        lin = lambda name, o, i: linear(prefix + name, o, i)
    w = {"kind": kind}
    w["in_norm"] = get("input_layernorm.weight", (hidden,))
    w["post_norm"] = get("post_attention_layernorm.weight", (hidden,))
    w["gate"] = lin("mlp.gate_proj", mlp_width, hidden)
    w["up"] = lin("mlp.up_proj", mlp_width, hidden)
    w["down"] = lin("mlp.down_proj", hidden, mlp_width)
    if kind == "attn":
        w["q"] = lin("self_attn.q_proj", 2 * HEADS * HEAD_DIM, hidden)
        w["k"] = lin("self_attn.k_proj", KV_HEADS * HEAD_DIM, hidden)
        w["v"] = lin("self_attn.v_proj", KV_HEADS * HEAD_DIM, hidden)
        w["o"] = lin("self_attn.o_proj", hidden, HEADS * HEAD_DIM)
        w["q_norm"] = get("self_attn.q_norm.weight", (HEAD_DIM,))
        w["k_norm"] = get("self_attn.k_norm.weight", (HEAD_DIM,))
    else:
        width = GDN_HEADS * GDN_DIM
        w["qkv"] = lin("linear_attn.in_proj_qkv", 3 * width, hidden)
        w["z"] = lin("linear_attn.in_proj_z", width, hidden)
        w["a"] = lin("linear_attn.in_proj_a", GDN_HEADS, hidden)
        w["b"] = lin("linear_attn.in_proj_b", GDN_HEADS, hidden)
        w["out"] = lin("linear_attn.out_proj", hidden, width)
        w["conv"] = get("linear_attn.conv1d.weight", (3 * width, 1, CONV))
        w["A_log"] = get("linear_attn.A_log", (GDN_HEADS,))
        w["dt_bias"] = get("linear_attn.dt_bias", (GDN_HEADS,))
        w["norm"] = get("linear_attn.norm.weight", (GDN_DIM,))
    if refiner:
        w["rkey"] = get("refiner_key", (16, 2048))
        w["rvalue"] = get("refiner_value", (16, 2048))
        w["rscale"] = get("refiner_scale", (), "F32")
    return w


def layer_kind(index):
    return "attn" if index % 4 == 3 else "gdn"


# ---------------------------------------------------------------- language model


def unpack_int4(packed, zero, out, inp):
    """The stored nibbles (0..15, the value plus 8) of a pack-quantized INT4
    weight [out, inp], and its zero points (-8..7) [out, inp / 32]. Column
    8j + i of a row is in bits 4i..4i+3 of word j; zero-point rows are packed
    the same way down the columns (section 13.1)."""
    shifts = torch.arange(0, 32, 4, dtype=torch.int32, device=packed.device)
    nibbles = ((packed[:, :, None] >> shifts) & 15).reshape(out, inp)
    zp = ((zero[:, None, :] >> shifts[None, :, None]) & 15).reshape(-1, inp // 32)[:out] - 8
    return nibbles, zp


def dequant_int4(packed, scale, zero, out, inp):
    """The bf16 weight of a pack-quantized INT4 Linear: (q - zp) * scale."""
    nibbles, zp = unpack_int4(packed, zero, out, inp)
    if WDT is not torch.bfloat16:  # the fp16 tiers: exact integers, one rounding
        w = (nibbles - 8 - zp.repeat_interleave(32, dim=1)).float() * scale.float().repeat_interleave(32, dim=1)
        return w.to(WDT).contiguous()
    w = (nibbles - 8).to(torch.bfloat16) - zp.to(torch.bfloat16).repeat_interleave(32, dim=1)
    return (w * scale.repeat_interleave(32, dim=1)).contiguous()


class Int4Linear:
    """An INT4 Linear kept 4-bit on the GPU and multiplied by PyTorch's own
    int4 kernel, `_weight_int4pack_mm` (path C of section 13.5). The kernel
    computes (u - 8) * scale + zero for a stored nibble u, so zero =
    -zp * scale gives the file's (q - zp) * scale; the bf16 rounding of that
    product is the only difference from the dequantised weight.

    Measured on an RTX 5070 Laptop (sm_120): one 6144x2048 product for one
    token takes 15 us against 79 us in bf16, and agrees with the dequantised
    weight to a cosine of 0.999999."""

    TILES = 4  # inner k tiles of the packed layout; 2, 4 and 8 all work, 4 was fastest

    def __init__(self, packed, scale, zero, out, inp):
        nibbles, zp = unpack_int4(packed, zero, out, inp)
        pairs = (nibbles[:, 0::2] << 4 | nibbles[:, 1::2]).to(torch.uint8).contiguous()
        self.packed = torch.ops.aten._convert_weight_to_int4pack(pairs, self.TILES)
        self.scales = torch.stack([scale.t(), (-(zp.to(torch.bfloat16) * scale)).t()], dim=-1).contiguous()
        self.out, self.inp = out, inp

    def __call__(self, x):
        y = torch.ops.aten._weight_int4pack_mm(x.reshape(-1, self.inp), self.packed, 32, self.scales)
        return y.view(*x.shape[:-1], self.out)

    def nbytes(self):
        return self.packed.numel() * self.packed.element_size() + self.scales.numel() * self.scales.element_size()

    def mapped(self, fn):
        """The same weight with its tensors replaced by fn(tensor) (moved
        between the card and a host copy)."""
        other = Int4Linear.__new__(Int4Linear)
        other.packed, other.scales, other.out, other.inp = fn(self.packed), fn(self.scales), self.out, self.inp
        return other


class Int8Linear:
    """A Linear weight kept as int8 with one scale per output row
    (symmetric), quantised at load from the bf16 weight. The DiT of the 6 GB
    tier uses it: it halves the DiT's 2.0 GiB of layer
    weights, so the DiT fits beside the language model while windows are
    rendered as the song is written.

    The scale is max|w| / 127 rounded up to a bf16 value, so the stored
    q * scale is exactly the dequantised weight and |q| <= 127. A product
    dequantises the weight into a bf16 scratch and uses the ordinary matmul:
    the DiT multiplies thousands of rows at once, so the extra pass over
    the weight costs little against the product itself."""

    def __init__(self, w):
        w32 = w.float()
        scale = (w32.abs().amax(1) / 127).clamp_min(1e-30)
        bf = scale.to(torch.bfloat16)
        # Round up where rounding went down (the next bf16 above a positive
        # value is the next bit pattern).
        bf = torch.where(bf.float() < scale, (bf.view(torch.int16) + 1).view(torch.bfloat16), bf)
        self.q = torch.round(w32 / bf.float()[:, None]).clamp(-127, 127).to(torch.int8)
        self.scale = bf
        self.out, self.inp = w.shape

    def weight(self):
        if WDT is torch.bfloat16:
            return self.q.to(torch.bfloat16) * self.scale[:, None]
        return (self.q.float() * self.scale.float()[:, None]).to(WDT)

    def __call__(self, x):
        return linear(x, self.weight())

    def nbytes(self):
        return self.q.numel() + self.scale.numel() * 2

    def mapped(self, fn):
        other = Int8Linear.__new__(Int8Linear)
        other.q, other.scale, other.out, other.inp = fn(self.q), fn(self.scale), self.out, self.inp
        return other


def int4_kernel_works(device):
    """Whether PyTorch's int4 kernel runs here and agrees with the plain
    dequantised product on a random weight (an accelerated path is trusted
    only after it has been compared with a plain one)."""
    if device == "cpu" or torch.cuda.get_device_capability(0) < (8, 0):
        return False
    try:
        g = torch.Generator(device="cpu").manual_seed(7)
        out, inp = 256, 512
        packed = torch.randint(-2**31, 2**31 - 1, (out, inp // 8), generator=g, dtype=torch.int64).to(torch.int32).to(device)
        zero = torch.randint(-2**31, 2**31 - 1, (out // 8, inp // 32), generator=g, dtype=torch.int64).to(torch.int32).to(device)
        scale = (torch.rand(out, inp // 32, generator=g) * 0.02 + 0.001).to(torch.bfloat16).to(device)
        x = torch.randn(3, inp, generator=g).to(torch.bfloat16).to(device)
        want = F.linear(x, dequant_int4(packed, scale, zero, out, inp)).float()
        got = Int4Linear(packed, scale, zero, out, inp)(x).float()
        cos = float(F.cosine_similarity(got.flatten(), want.flatten(), dim=0))
        return math.isfinite(cos) and cos > 0.9999
    except Exception as e:  # not built for this GPU, or an older PyTorch
        log(f"the int4 kernel is not usable here: {type(e).__name__}: {e}")
        return False


def int4_linear(st, device, kernel):
    """Read a pack-quantized INT4 Linear (asymmetric, group 32, section 13.1),
    kept packed for the int4 kernel when `kernel`, else dequantised to bf16."""
    def read(name, out, inp):
        packed = st.get(name + ".weight_packed", (out, inp // 8), "I32", device)
        scale = st.get(name + ".weight_scale", (out, inp // 32), "BF16", device)
        zero = st.get(name + ".weight_zero_point", ((out + 7) // 8, inp // 32), "I32", device)
        shape = st.get(name + ".weight_shape", (2,), "I64")
        if shape.tolist() != [out, inp]:
            raise ModelError(f"{name}: stored shape {shape.tolist()}, expected {[out, inp]}")
        if kernel:
            return Int4Linear(packed, scale, zero, out, inp)
        return dequant_int4(packed, scale, zero, out, inp)

    return read


def fp8_linear(st, device):
    """Read an FP8 (e4m3) Linear with its per-row scale (section 13.3) and
    dequantise it to bf16. Activations stay bf16: weight-only, which is
    closer to the bf16 model than the dynamic fp8 activations of vLLM."""
    def read(name, out, inp):
        w8 = st.get(name + ".weight", (out, inp), "F8_E4M3", device)
        scale = st.get(name + ".weight_scale", (out, 1), "F32", device)
        return (w8.float() * scale).to(WDT).contiguous()

    return read


def sampler_state(stage, head, length, device):
    """The sampler's state on the card for one stage (section 5.4 as
    `sample_token` does it, drawn by `LoopLM.sample_from`): the recipe, the
    rows scored (`head`), the ids of the penalty window (a ring whose empty
    slots hold the out-of-range id len(head)), penalty**count for every
    possible count, the tokens drawn so far for the host to read (`out`, a
    page-locked `host` mirror) and their count. The next input `tok` lives
    with the caches."""
    recipe = SAMPLING[stage]
    s = {"stage": stage, "recipe": recipe, "head": head}
    window = int(recipe["window"] or 0) if float(recipe["penalty"]) != 1.0 else 0
    s["window"] = window
    if window:
        s["ring"] = torch.full((window,), head.shape[0], dtype=torch.long, device=device)
        s["ring_at"] = torch.zeros(1, dtype=torch.long, device=device)
        s["ones"] = torch.ones(window, dtype=torch.float32, device=device)
        s["powers"] = torch.tensor([float(recipe["penalty"]) ** c for c in range(window + 1)], dtype=torch.float32, device=device)
    s["out"] = torch.zeros(length, dtype=torch.long, device=device)
    s["count"] = torch.zeros(1, dtype=torch.long, device=device)
    s["host"] = torch.zeros(length, dtype=torch.long, pin_memory=str(device) != "cpu")
    return s


class LoopLM(Movable):
    """The looped Qwen3.5-2B language model (sections 6.1-6.5).

    Physical layers 0-7, then the core 8-15 `depth` times, then 16-23; every
    core visit has its own attention cache and DeltaNet state, and a learned
    boundary rewrites the stream before each visit.

    The embedding (which is also the output head, 1.1 GB) is read into host
    memory. The card holds a copy only while text is written (the plan and
    the score); the music stage reads and scores only its 32,770 rows
    (`music_head`), as upstream's split vocabulary does (section 6.4)."""

    WEIGHTS = ("layers", "norm", "projection", "scale", "decay", "music_head", "music_ids", "table")

    def __init__(self, folder, precision, device, depth=None, cancelled=None):
        self.device = device
        self.precision = precision
        cfg = json.load(open(os.path.join(folder, "config.json"), encoding="utf-8"))
        text = cfg.get("text_config") or cfg
        want = {"hidden_size": 2048, "num_hidden_layers": 24, "intermediate_size": 6144, "vocab_size": 280845, "head_dim": 256,
                "num_attention_heads": 8, "num_key_value_heads": 2, "linear_num_key_heads": 16, "linear_num_value_heads": 16,
                "linear_key_head_dim": 128, "linear_value_head_dim": 128, "linear_conv_kernel_dim": 4}
        for key, value in want.items():
            if text.get(key) != value:
                raise ModelError(f"language model config: {key} is {text.get(key)}, expected {value}")
        loop = json.load(open(os.path.join(folder, "loop", "config.json"), encoding="utf-8"))
        if loop.get("injection") != "orthoinj" or loop.get("layout") != [8, 8, 8]:
            raise ModelError("unexpected loop configuration")
        self.ortho_eps = float(loop.get("ortho_eps", 1e-6))
        self.depth = int(depth or loop.get("depth", 2))
        if self.depth not in (1, 2, 3):
            raise ValueError("loop depth must be 1, 2 or 3")
        self.tok = load_lm_tokenizer(folder)

        st = SafeTensors(os.path.join(folder, "model.safetensors"))
        self.kernel = precision == "int4" and ACT is torch.bfloat16 and int4_kernel_works(device)
        linear = {"bf16": None, "int4": int4_linear(st, device, self.kernel), "fp8": fp8_linear(st, device)}[precision]
        pre = "model.language_model."
        self.embed_host = st.get(pre + "embed_tokens.weight", (280845, 2048), "BF16")
        self.embed = None
        self.norm = st.get(pre + "norm.weight", (2048,), "BF16", device, act_to())
        self.layers = []
        for i in range(24):
            if cancelled is not None and cancelled():
                raise Cancelled()
            self.layers.append(layer_weights(st, f"{pre}layers.{i}.", layer_kind(i), 2048, 6144, device, linear=linear))
        st.require_all_used()
        st.close()

        st = SafeTensors(os.path.join(folder, "loop", "weights.safetensors"))
        projection = st.get("projection.weight", (2048, 2048), "BF16", device, weight_to())
        log_a = st.get("log_a", (2048,), "BF16", device)
        dt_bias = st.get("dt_bias", (2048,), "BF16", device)
        st.require_all_used()
        st.close()
        if not all(bool(torch.isfinite(t).all()) for t in (projection, log_a, dt_bias)):
            raise ModelError("the loop weights are not finite")
        step = F.softplus(dt_bias.float())
        self.projection = projection
        self.scale = step.to(torch.bfloat16).to(ACT)
        self.decay = torch.exp(-step * log_a.float().exp()).to(torch.bfloat16).to(ACT)

        self.layout = list(range(8)) + list(range(8, 16)) * self.depth + list(range(16, 24))
        self.slots = []  # (kind, slot index) for every logical layer
        counts = {"attn": 0, "gdn": 0}
        for phys in self.layout:
            kind = layer_kind(phys)
            self.slots.append((kind, counts[kind]))
            counts[kind] += 1
        self.attn_slots, self.gdn_slots = counts["attn"], counts["gdn"]
        # Rows of the head the music stage may emit, in ascending id order so
        # that ties still go to the lowest id (section 6.4).
        ids = torch.tensor([EOS, IM_END] + list(range(MUSIC_FIRST, MUSIC_LAST + 1)))
        self.music_head = self.embed_host.index_select(0, ids).to(device=device, dtype=WDT).contiguous()
        self.music_ids = ids.to(device)
        # The loop's initial-state table: randn(24576, 2048) from a CPU
        # generator seeded 42, / sqrt(2048), cast to bf16 (section 6.3).
        g = torch.Generator(device="cpu").manual_seed(42)
        self.table = (torch.randn(CONTEXT, 2048, generator=g) / math.sqrt(2048)).to(torch.bfloat16).to(ACT).to(device)
        self.state = None
        self.graph = None
        self.gen = torch.Generator(device=device)  # the sampler's; reseeded for every stage call

    def weight_bytes(self):
        """Bytes of the language model on the card, without caches."""
        total = 0
        for w in self.layers:
            for value in w.values():
                if isinstance(value, Int4Linear):
                    total += value.nbytes()
                elif isinstance(value, torch.Tensor):
                    total += value.numel() * value.element_size()
        extra = [self.norm, self.projection, self.music_head] + ([self.embed] if self.embed is not None else [])
        return total + sum(t.numel() * t.element_size() for t in extra)

    def moved(self):
        self.release()
        self.embed = None

    def text_rows(self, on):
        """Put the whole embedding on the card (to write text) or leave only
        the music rows there (to write music)."""
        if on and self.embed is None:
            self.release()
            self.embed = self.embed_host.to(self.device, WDT)
        elif not on and self.embed is not None:
            self.release()
            self.embed = None

    # ------------------------------------------------------------ pieces

    def initial_table(self, rows):
        """The first `rows` rows of the loop's initial-state table."""
        return self.table[:rows]

    def boundary(self, h, write, initial):
        """The loop boundary before a core visit (section 6.3). The first
        visit writes P(h) * scale and starts from the table rows; later
        visits decay the stream that left the previous visit."""
        if write is None:
            write = linear(h, self.projection) * self.scale
            state = initial
        else:
            state = h
        r = state * self.decay
        w32 = write.float()
        c = (r.float() * w32).sum(-1, keepdim=True) / ((w32 * w32).sum(-1, keepdim=True) + self.ortho_eps)
        r = (r.float() - c * w32).to(ACT)
        return r + write, write

    def allocate(self, length, music=False, stage=None):
        """Caches for a sequence of up to `length` positions. With `music`
        the decoded tokens are music tokens, looked up in `music_head`;
        otherwise the whole embedding must be on the card (`text_rows`).
        `stage` (default plan or music) picks the sampling recipe that the
        decode graph carries."""
        self.release()
        if not music and self.embed is None:
            raise RuntimeError("the language model's text rows are not on the card")
        dev = self.device
        n = min(CONTEXT, int(length))
        s = {"length": n, "music": music}
        s["k"] = [torch.zeros(KV_HEADS, n, HEAD_DIM, dtype=kv_dtype(), device=dev) for _ in range(self.attn_slots)]
        s["v"] = [torch.zeros(KV_HEADS, n, HEAD_DIM, dtype=kv_dtype(), device=dev) for _ in range(self.attn_slots)]
        s["S"] = [torch.zeros(GDN_HEADS, GDN_DIM, GDN_DIM, dtype=torch.float32, device=dev) for _ in range(self.gdn_slots)]
        s["conv"] = [torch.zeros(3 * GDN_HEADS * GDN_DIM, CONV - 1, dtype=ACT, device=dev) for _ in range(self.gdn_slots)]
        s["cos"], s["sin"] = rope_tables(torch.arange(n, device=dev))
        s["table"] = self.initial_table(n)
        s["arange"] = torch.arange(n, device=dev)
        s["lookup"] = self.music_head if music else self.embed
        s["tok"] = torch.zeros(1, dtype=torch.long, device=dev)
        s["pos"] = torch.zeros(1, dtype=torch.long, device=dev)
        stage = stage or ("music" if music else "plan")
        s.update(sampler_state(stage, self.music_head if music else self.embed[: STAGE_LIMIT[stage]], n, dev))
        self.state = s

    def release(self):
        self.graph = None
        self.state = None

    def rows(self, ids):
        """Embedding rows for token ids, from the card or the host copy."""
        if self.embed is not None:
            return F.embedding(torch.tensor(ids, device=self.device), self.embed).to(ACT)
        return self.embed_host.index_select(0, torch.tensor(ids)).to(self.device, ACT)

    def prefill(self, ids):
        """Run `ids` from position 0, filling the caches; returns the final
        normed hidden state of the last position [1, 2048]."""
        s = self.state
        n = len(ids)
        if n > s["length"]:
            raise ValueError("the prompt does not fit the language model's context")
        h = self.rows(ids)
        cos, sin = s["cos"][:n], s["sin"][:n]
        write = None
        for (kind, slot), phys in zip(self.slots, self.layout):
            if phys == 8:
                h, write = self.boundary(h, write, s["table"][:n])
            cache = {}
            h = layer_sequence(self.layers[phys], h, cos, sin, causal=True, cache=cache)
            if kind == "attn":
                s["k"][slot][:, :n] = cache["k"].transpose(0, 1)
                s["v"][slot][:, :n] = cache["v"].transpose(0, 1)
            else:
                s["S"][slot].copy_(cache["state"])
                s["conv"][slot].copy_(cache["conv"])
        return norm1p(h[-1:], self.norm)

    def step(self):
        """One token: reads s["tok"] and s["pos"], updates the caches in
        place, returns the final normed hidden state [1, 2048]. Written
        without host round trips so it can be captured as a CUDA graph."""
        s = self.state
        pos = s["pos"]
        h = F.embedding(s["tok"], s["lookup"]).to(ACT)
        cos, sin = s["cos"].index_select(0, pos), s["sin"].index_select(0, pos)
        initial = s["table"].index_select(0, pos)
        mask = (s["arange"] <= pos).view(1, 1, 1, -1)
        write = None
        for (kind, slot), phys in zip(self.slots, self.layout):
            w = self.layers[phys]
            if phys == 8:
                h, write = self.boundary(h, write, initial)
            x = norm1p(h, w["in_norm"])
            if kind == "attn":
                q, k, v, gate = attention_qkv(w, x, cos, sin)
                kc, vc = s["k"][slot], s["v"][slot]
                kc.index_copy_(1, pos, k.transpose(0, 1).to(kc.dtype))
                vc.index_copy_(1, pos, v.transpose(0, 1).to(vc.dtype))
                o = F.scaled_dot_product_attention(q.transpose(0, 1)[None].to(kc.dtype), kc[None], vc[None], attn_mask=mask, enable_gqa=True)
                mixed = attention_out(w, o[0].transpose(0, 1).to(ACT), gate)
            else:
                qkv = linear(x, w["qkv"])
                window = torch.cat([s["conv"][slot], qkv.t()], dim=1)
                s["conv"][slot].copy_(window[:, 1:])
                conv = F.silu((window.float() * w["conv"][:, 0, :].float()).sum(-1).to(x.dtype))[None]
                q, k, v, g, beta, z, _ = gdn_inputs(w, x, conv)
                S = s["S"][slot]
                S.mul_(torch.exp(g[0])[:, None, None])
                kv = torch.bmm(k[0].unsqueeze(1), S).squeeze(1)
                delta = (v[0] - kv) * beta[0][:, None]
                S.add_(k[0][:, :, None] * delta[:, None, :])
                o = torch.bmm(q[0].unsqueeze(1), S).squeeze(1)
                mixed = linear(gated_norm(o[None].to(x.dtype), z, w["norm"]).reshape(1, -1), w["out"])
            h = h + mixed
            h = h + mlp(w, norm1p(h, w["post_norm"]))
        return norm1p(h, self.norm)

    def sample_from(self, hidden):
        """The next token from `hidden`, drawn on the card exactly as
        `sample_token` draws it on the host (section 5.4: window penalty,
        temperature, softmax, stable sort so ties go to the lowest id, top-k,
        top-p on the renormalised top-k mass), then recorded: it becomes the
        next input (`tok`), enters the penalty window and is written to `out`
        for the host, as -1 when the scores were not finite.

        No host round trip, so it is captured in the decode graph. The draw
        is torch.multinomial's own for one sample (an Exp(1) variate per
        candidate, argmax of p / q) from the same generator, so a seed gives
        the same tokens as the reference sampler."""
        s = self.state
        recipe = s["recipe"]
        logits = linear(hidden, s["head"])[0].float()
        finite = torch.isfinite(logits).all()
        if s["window"]:
            ring = s["ring"]
            padded = torch.cat([logits, logits.new_zeros(1)])  # the last row takes the empty slots
            counts = torch.zeros_like(padded).index_add_(0, ring, s["ones"])
            factor = s["powers"].index_select(0, counts.index_select(0, ring).long())
            values = padded.index_select(0, ring)
            padded = padded.index_put((ring,), torch.where(values < 0, values * factor, values / factor))
            logits = padded[:-1]
        probs = torch.softmax(logits / max(float(recipe["temperature"]), 1e-5), dim=-1)
        values, order = torch.sort(probs, descending=True, stable=True)
        k = int(recipe["top_k"] or 0)
        if 0 < k < values.numel():
            values, order = values[:k], order[:k]
        top_p = float(recipe["top_p"] if recipe["top_p"] is not None else 1.0)
        if top_p < 1.0:
            before = torch.cumsum(values, 0) - values
            keep = before < top_p * values.sum()
            keep[0] = True
            values = values * keep
        values = torch.where(finite, torch.nan_to_num(values, nan=0.0, posinf=0.0, neginf=0.0), torch.zeros_like(values))
        values[0] = values[0] + (~finite).float() + (values.sum() <= 0).float()
        q = torch.empty_like(values).exponential_(1, generator=self.gen)
        token = order.index_select(0, torch.argmax(values / q).view(1))
        s["out"].index_copy_(0, s["count"] % s["out"].shape[0], torch.where(finite, token, torch.full_like(token, -1)))
        s["tok"].copy_(token)
        if s["window"]:
            s["ring"].index_copy_(0, s["ring_at"], token)
            s["ring_at"].copy_((s["ring_at"] + 1) % s["window"])
        s["count"].add_(1)

    def decode_step(self):
        """Feed `tok` at `pos`, then sample the next token (graph-safe)."""
        hidden = self.step()
        self.state["pos"].add_(1)
        self.sample_from(hidden)

    def capture(self):
        """Capture `decode_step` (the model step and the sampler) as one
        CUDA graph for this cache and recipe. Warm-up steps write positions
        0-1 and draw from the generator; `start` resets both before use."""
        self.graph = None
        if self.device == "cpu" or os.environ.get("SONATINA_NO_GRAPH") == "1":
            return False
        try:
            side = torch.cuda.Stream()
            side.wait_stream(torch.cuda.current_stream())
            with torch.cuda.stream(side):
                for _ in range(2):
                    self.decode_step()
            torch.cuda.current_stream().wait_stream(side)
            graph = torch.cuda.CUDAGraph()
            # The sampler's generator is not the default one; PyTorch 2.15
            # registers every generator a capture uses by itself, so each
            # replay draws new numbers and `manual_seed` reaches the graph
            # (registering it by hand is a deprecated no-op there).
            # Thread-local capture: the read-ahead thread may pin host
            # memory meanwhile, which is no work on this stream.
            with torch.cuda.graph(graph, capture_error_mode="thread_local"):
                self.decode_step()
            self.graph = graph
            return True
        except Exception as e:  # an op that cannot be captured: run eagerly
            log(f"CUDA graph capture failed, decoding eagerly: {type(e).__name__}: {e}")
            self.graph = None
            torch.cuda.synchronize()
            return False

    def start(self, seed, history, hidden, pos):
        """Begin sampling after a prefill: seed the generator, fill the
        penalty window with this stage's ids so far (`history`, local ids),
        and draw the first token from the prefill's `hidden`. The next
        token is fed at position `pos`."""
        s = self.state
        self.gen.manual_seed(int(seed))
        s["count"].zero_()
        s["pos"].fill_(int(pos))
        if s["window"]:
            last = history[-s["window"]:]
            ring = [int(t) for t in last] + [s["head"].shape[0]] * (s["window"] - len(last))
            s["ring"].copy_(torch.tensor(ring, dtype=torch.long))
            s["ring_at"].fill_(len(last) % s["window"])
        self.sample_from(hidden)

    def run(self, n):
        """Queue `n` more decode steps (graph replays when captured); they
        run on the card while the host goes on."""
        for _ in range(n):
            if self.graph is not None:
                self.graph.replay()
            else:
                self.decode_step()

    def fetch(self, begin, n):
        """Copy sampled tokens [begin, begin + n) to page-locked host
        memory without waiting; returns (host view, event or None)."""
        s = self.state
        host = s["host"][begin:begin + n]
        host.copy_(s["out"][begin:begin + n], non_blocking=self.device != "cpu")
        if self.device == "cpu":
            return host, None
        event = torch.cuda.Event()
        event.record()
        return host, event

    def advance(self, token, pos):
        """Decode one more token at position `pos`; returns the hidden state
        (the checks' greedy runs; songs use `start`, `run` and `fetch`)."""
        s = self.state
        if s["music"]:
            token = 0 if token == EOS else 1 if token == IM_END else token - MUSIC_FIRST + 2
        s["tok"].fill_(int(token))
        s["pos"].fill_(int(pos))
        return self.step()

    def logits(self, hidden, stage):
        """Scores of the ids the stage may write: the music head's local ids
        for music, ids below the music range for the plan, ids below EOS for
        the score (section 5.4's masks, applied by not computing the rest)."""
        if stage == "music":
            head = self.music_head
        else:
            head = self.embed[: STAGE_LIMIT[stage]]
        return linear(hidden, head)[0].float()


# ---------------------------------------------------------------- sampling


def penalize(logits, history, penalty, window):
    """The window repetition penalty (section 5.4): each id among the last
    `window` of this stage's ids has its logit divided by penalty**count
    when positive, multiplied when negative."""
    if not window or penalty == 1 or not history:
        return logits
    counts = {}
    for token in history[-window:]:
        counts[token] = counts.get(token, 0) + 1
    rows = torch.tensor(list(counts), dtype=torch.long, device=logits.device)
    factor = torch.tensor([float(penalty) ** c for c in counts.values()], dtype=torch.float32, device=logits.device)
    values = logits[rows]
    return logits.index_put((rows,), torch.where(values < 0, values * factor, values / factor))


def sample_token(logits, recipe, history, generator, forbidden=None):
    """One token from float32 logits (section 5.4): mask, window penalty,
    temperature, softmax, top-k (ties to the lowest id), top-p on the
    renormalised top-k mass, multinomial. Returns (index, finite) with one
    host round trip; non-finite logits are never sampled from."""
    finite = torch.isfinite(logits).all()
    if forbidden is not None:
        logits = logits.masked_fill(forbidden, -math.inf)
    logits = penalize(logits, history, recipe["penalty"], recipe["window"])
    probs = torch.softmax(logits / max(float(recipe["temperature"]), 1e-5), dim=-1)
    values, order = torch.sort(probs, descending=True, stable=True)
    k = int(recipe["top_k"] or 0)
    if 0 < k < values.numel():
        values, order = values[:k], order[:k]
    top_p = float(recipe["top_p"] if recipe["top_p"] is not None else 1.0)
    if top_p < 1.0:
        before = torch.cumsum(values, 0) - values
        keep = before < top_p * values.sum()
        keep[0] = True
        values = values * keep
    # A non-finite row is replaced by a harmless one so the device never
    # sees NaN probabilities; the caller refuses the result.
    values = torch.where(finite, torch.nan_to_num(values, nan=0.0, posinf=0.0, neginf=0.0), torch.zeros_like(values))
    values[0] = values[0] + (~finite).float() + (values.sum() <= 0).float()
    pick = torch.multinomial(values, 1, generator=generator)
    out = torch.stack([order[pick[0]], finite.long()]).tolist()
    return out[0], bool(out[1])


# ---------------------------------------------------------------- plan text


def is_instrumental(lyrics):
    """Empty lyrics, or only [*] lines and [mm:ss]/[section] tags (section 5.2)."""
    text = str(lyrics or "")
    if not text.strip():
        return True
    for line in text.splitlines():
        s = line.strip()
        if not s or re.fullmatch(r"\[\s*\*\s*\]", s) or re.fullmatch(r"(?:\[\d{1,2}:\d{2}\]\s*)*(?:\[[^]]+\]\s*)+", s):
            continue
        return False
    return True


def respect_lead(plan, requested):
    """Keep an unambiguous lead-voice request in the sampled description.
    Only edit the caption field, never the lyrics or a duet."""
    if re.search(r"不要|不用|拒绝|避免|别用|合唱|对唱|男女|duet|\b(no|not|without|avoid)\b", requested, re.I):
        return plan
    female = re.search(r"女声|女聲|女主唱|女歌手|\bfemale (?:vocal|lead|voice|singer)", requested, re.I)
    male = re.search(r"男声|男聲|男主唱|男歌手|\bmale (?:vocal|lead|voice|singer)", requested, re.I)
    if bool(female) == bool(male):
        return plan
    opposing, wanted = ("male", "female") if female else ("female", "male")
    def adjust(field):
        text = field.group()
        text = re.sub(rf"\b{opposing}\b(?= (?:[a-z]+ ){{0,3}}(?:vocals?|singing|singer|lead|voice|tenor|baritone|soprano|alto)\b)", wanted, text, flags=re.I)
        wrong_range = "tenor|baritone" if female else "soprano|alto"
        return re.sub(rf"\b{wanted} (?:{wrong_range})\b", wanted, text, flags=re.I)
    return re.sub(r"(?m)^caption:[^\n]*(?:\n[ \t]+[^\n]*)*", adjust, plan)


def reference_plan(plan, request):
    """Keep the supplied style in both the music prefix and DiT condition.

    An ABC melody can dominate the plan and an inferred arrangement can
    contradict even an explicit genre. Quote as a single YAML scalar, so
    text from the form cannot add fields, sections or special tokens.
    """
    caption = " ".join(request.replace("<", " ").replace(">", " ").split())
    if not caption:
        return plan
    field = "caption: " + json.dumps(caption, ensure_ascii=False)
    updated, count = re.subn(r"(?m)^caption:[^\n]*(?:\n[ \t]+[^\n]*)*", lambda _: field, plan, count=1)
    if not count:
        updated = plan.replace("</think>", "\n" + field + "\n</think>", 1)
    return updated


def user_prompt(caption, lyrics):
    caption = caption.strip()
    if not caption:
        raise ValueError("the description is empty")
    lyrics = lyrics.replace("\r\n", "\n").replace("\r", "\n")
    lyrics = "\n".join(line.strip() for line in lyrics.splitlines())
    if is_instrumental(lyrics):
        lyrics = "[Instrumental]"
    # options_from checks 4096 characters of *content*. Counting the
    # headings against that limit used to silently cut off the last line.
    return f"# Caption\n{caption}\n\n# Lyric\n{lyrics}\n"


def chat_prompt(user, abc):
    """The byte-exact chat string (section 5.2); the system prompt is
    right-stripped as in training."""
    user = user + "\n\n# Reference\nnone\nuse_abc: " + ("true" if abc else "false")
    return f"<|im_start|>system\n{SYSTEM_PROMPT.rstrip()}<|im_end|>\n<|im_start|>user\n{user}<|im_end|>\n<|im_start|>assistant\n"


def usable_caption(value):
    if not isinstance(value, str):
        return None
    text = value.strip()
    return text if text and text.casefold() not in {"n/a", "none", "null"} else None


def yaml_module():
    try:
        import yaml

        return yaml
    except ImportError:  # PyYAML only comes with huggingface_hub (risk R15)
        return None


def plan_mapping(body):
    """The plan's YAML as a mapping. Without PyYAML, a strict reader of the
    flat mapping the plan is: `key: value` lines, a long value folded onto
    indented lines that follow it (joined with single spaces, as YAML folds a
    plain scalar), quotes removed; anything else is refused."""
    yaml = yaml_module()
    if yaml is not None:
        try:
            parsed = yaml.safe_load(body)
        except Exception as e:
            raise ValueError(f"the plan is not valid YAML: {e}") from e
        if not isinstance(parsed, dict):
            raise TypeError("the plan is not a mapping")
        return parsed
    raw = {}
    order = []
    for line in body.splitlines():
        if not line.strip():
            continue
        if line[0] in " \t":
            if not order:
                raise ValueError(f"the plan starts with an indented line: {line[:40]}")
            raw[order[-1]] = (raw[order[-1]] + " " + line.strip()).strip()
            continue
        m = re.fullmatch(r"([a-z_]+):(?:[ \t]+(.*))?", line.rstrip())
        if not m or m.group(1) in raw:
            raise ValueError(f"the plan has a line that is not a field: {line[:40]}")
        raw[m.group(1)] = (m.group(2) or "").strip()
        order.append(m.group(1))
    out = {}
    for key in order:
        value = raw[key]
        if len(value) >= 2 and value[0] == value[-1] == "'":
            value = value[1:-1].replace("''", "'")
        elif len(value) >= 2 and value[0] == value[-1] == '"':
            try:
                value = json.loads(value)
            except ValueError:
                value = value[1:-1]
        elif re.fullmatch(r"[-+]?\d+", value):
            value = int(value)
        elif re.fullmatch(r"[-+]?(\d+\.\d*|\.\d+)([eE][-+]?\d+)?", value):
            value = float(value)
        elif value in ("", "~", "null", "Null", "NULL"):
            value = None
        out[key] = value
    return out


def parse_plan(text):
    """The plan's fields the DiT uses (section 5.3 step 6)."""
    body = text.replace("<think>", "").replace("</think>", "").strip()
    parsed = plan_mapping(body)
    result = {}
    for key in ("caption", "bpm", "keyscale", "timesignature", "duration", "language"):
        value = parsed.get(key)
        if key == "caption":
            value = usable_caption(value)
        if value in (None, "", "N/A"):
            continue
        if key == "timesignature":
            value = str(value)
        result[key] = value
    return result


def plan_duration(meta):
    value = meta.get("duration")
    if isinstance(value, bool):
        raise TypeError("the plan's duration is not a number")
    try:
        d = float(value)
    except (TypeError, ValueError) as e:
        raise ValueError("the plan's duration is not a number") from e
    if not math.isfinite(d):
        raise ValueError("the plan's duration is not a number")
    return d


def forced_plan(text, given):
    """Where the plan departs from the given values (section 5.3 step 5):
    the plan cut at the first given field that is missing or different,
    with that field written as given; None when all read as given."""
    fields = [(m.start(), m.group(1), m.group(2).strip()) for m in re.finditer(r"(?m)^([a-z_]+):(.*)$", text)]
    for key in PLAN_FIELDS:
        if key not in given:
            continue
        written = next((f for f in fields if f[1] == key), None)
        if written is not None and written[2] == given[key]:
            continue
        if written is not None:
            cut = written[0]
        else:
            later = [f[0] for f in fields if f[1] in PLAN_FIELDS and PLAN_FIELDS.index(f[1]) > PLAN_FIELDS.index(key)]
            cut = min(later) if later else text.index("</think>")
        return text[:cut] + f"{key}: {given[key]}\n"
    return None


def replace_plan_duration(text, seconds):
    """Rewrite only the plan's duration value (section 5.3 step 8)."""
    value = format(seconds, ".15g")
    start = text.index("<think>") + len("<think>")
    end = text.index("</think>", start)
    body = text[start:end]
    yaml = yaml_module()
    if yaml is not None:
        node = yaml.compose(body)
        if not isinstance(node, yaml.MappingNode):
            raise TypeError("the plan is not a mapping")
        matches = [v for k, v in node.value if k.value == "duration"]
        if len(matches) > 1:
            raise ValueError("the plan has two durations")
        if matches:
            f = matches[0]
            return text[: start + f.start_mark.index] + value + text[start + f.end_mark.index:]
    else:
        m = list(re.finditer(r"(?m)^duration:[ \t]*([^\n]*)$", body))
        if len(m) > 1:
            raise ValueError("the plan has two durations")
        if m:
            return text[: start + m[0].start(1)] + value + text[start + m[0].end(1):]
    return text[:end].rstrip() + f"\nduration: {value}\n" + text[end:]


def completed_abc_prefix(text):
    """A score cut after its last complete bar line, or "" (section 5.3)."""
    header = re.search(r"^K:[^\n]*\n", text, re.M)
    if header is None:
        return ""
    body = text[header.end():]
    excluded = re.compile(r'^\s*(?:%|[A-Za-z]:).*?$|"[^"\n]*"|%[^\n]*', re.M)
    notation = excluded.sub(lambda m: " " * len(m[0]), body)
    boundary = None
    for m in re.finditer(r"\|(?:\||\]|:)?|:\|", notation):
        boundary = m.end()
    if boundary is None or not re.search(r"[A-Ga-gzZ]", notation[:boundary]):
        return ""
    return text[: header.end() + boundary]


def number_text(value):
    """A given number as the plan writes it: integral floats as ints."""
    if isinstance(value, float) and value.is_integer():
        return str(int(value))
    return str(value)


class SongWriter:
    """The language model's stages for one song (section 5.3): the plan,
    with given fields forced in, an optional ABC score, then the music
    tokens. `emit` gets progress; `cancelled()` is checked every token.

    The stages are separate calls (`plan`, `score`, `music`) so that the
    caller can prepare the audio models in between and render windows while
    the music is still being written (`on_code`)."""

    def __init__(self, lm, emit, cancelled):
        self.lm = lm
        self.emit = emit
        self.cancelled = cancelled
        self.tokens_per_second = 0.0
        self.graph = False

    def encode(self, text):
        return self.lm.tok.encode(text, add_special_tokens=False).ids

    def decode(self, ids):
        return self.lm.tok.decode(ids, skip_special_tokens=False)

    def prepare(self, length, stage):
        music = stage == "music"
        self.lm.text_rows(not music)
        self.lm.allocate(length, music, stage)
        self.graph = self.lm.capture()

    # Decode steps queued ahead of the host, in batches: the card never
    # waits for Python, and a stop is seen at most two batches late (the
    # extra steps are thrown away; every stage starts with a fresh prefill).
    BATCH = 8

    def sample(self, stage, prefix, ids, seed, limit, on_token=None):
        """Prefill `prefix + ids`, then decode until a stop, the limit or the
        end of the cache. Appends to `ids`; returns (reason, stop). Time
        spent inside `on_token` (rendering) does not count as decoding.

        Sampling runs on the card inside the decode graph (`sample_from`),
        each step feeding the next; the host only reads the tokens back,
        a batch at a time, to check stops, cancel and progress."""
        lm = self.lm
        seq = prefix + ids
        remaining = min(limit - len(ids), lm.state["length"] - len(seq))
        if remaining <= 0:
            return "length", None
        music = stage == "music"
        to_local = (lambda t: 0 if t == EOS else 1 if t == IM_END else t - MUSIC_FIRST + 2) if music else (lambda t: t)
        if lm.state["stage"] != stage:
            raise RuntimeError(f"the language model is prepared for {lm.state['stage']}, not {stage}")
        hidden = lm.prefill(seq)
        lm.start(seed, [to_local(t) for t in ids], hidden, len(seq))
        started = time.time()
        outside = 0.0
        made = 0
        reason, stop = "length", None
        flights = [(0, 1, lm.fetch(0, 1))]
        issued = 1
        try:
            while flights and reason == "length":
                while issued < remaining and issued - flights[0][0] < 2 * self.BATCH:
                    n = min(self.BATCH, remaining - issued)
                    lm.run(n)
                    flights.append((issued, issued + n, lm.fetch(issued, n)))
                    issued += n
                begin, end, (host, event) = flights.pop(0)
                if event is not None:
                    event.synchronize()
                for index, local in enumerate(host.tolist(), begin):
                    if self.cancelled():
                        raise Cancelled()
                    if local < 0:
                        # Issue #17 upstream: a NaN that reaches the sampler
                        # turns the song into a buzz. Stop instead.
                        raise RuntimeError(f"the language model produced non-finite scores at token {index} of the {stage} stage")
                    token = (EOS if local == 0 else IM_END if local == 1 else local - 2 + MUSIC_FIRST) if music else local
                    ids.append(token)
                    made += 1
                    if on_token is not None:
                        clock = time.time()
                        on_token(token, index + 1)
                        outside += time.time() - clock
                    if music:
                        if token in STOPS:
                            reason, stop = "stop", token
                            break
                    elif token in PLAN_STOPS:
                        reason, stop = "stop", token
                        break
                    elif stage == "abc" and "</abc>" in self.decode(ids[-16:]):
                        reason, stop = "stop", "</abc>"
                        break
        finally:
            # Steps queued past a stop or a cancel finish before the caches
            # they write are released.
            if lm.device != "cpu":
                torch.cuda.current_stream().synchronize()
        elapsed = time.time() - started - outside
        self.tokens_per_second = made / elapsed if elapsed > 0 else 0.0
        return reason, stop

    def plan(self, o):
        """o: caption, lyrics, abc, duration (0 = the model chooses), bpm,
        keyscale, timesignature, seed. Returns the song so far: the plan
        text and fields, and the condition for the DiT."""
        seed = int(o["seed"])
        user = user_prompt(o["caption"], o["lyrics"])
        chat = chat_prompt(user, o["abc"])
        maximum = MAX_DURATION
        requested = float(o.get("duration") or 0)
        music_limit = math.floor((requested or maximum) * FRAME_RATE)
        if not 2 <= music_limit <= MAX_DURATION * FRAME_RATE:
            raise ValueError("the duration must be between 0.08 and 600 seconds")
        given = {}
        for key in ("bpm", "keyscale", "timesignature"):
            if o.get(key) not in (None, ""):
                given[key] = number_text(o[key])
        if requested:
            given["duration"] = format(min(requested, maximum), ".15g")
        prefix = self.encode(chat)
        clock = time.time()
        self.prepare(len(prefix) + PLAN_LIMIT + 64, "plan")
        attempt, forcing, ids = 0, 0, []
        plan_tokens = 0

        def plan_progress(token, count):
            nonlocal plan_tokens
            plan_tokens += 1
            if plan_tokens % 8 == 0:
                self.emit({"stage": "plan", "attempt": attempt, "tokens": plan_tokens})

        while True:
            if not ids and "bpm" in given:
                ids = self.encode(f"<think>\nbpm: {given['bpm']}\n")
            self.emit({"stage": "plan", "attempt": attempt, "tokens": plan_tokens})
            reason, stop = self.sample("plan", prefix, ids, seed + attempt * RETRY_SEED_STRIDE, PLAN_LIMIT, plan_progress)
            if stop == THINK_END and (not ids or ids[-1] != THINK_END):
                ids.append(THINK_END)
            try:
                text = self.decode(ids)
                if "</think>" not in text:
                    raise ValueError("the language model did not close the plan")
                plan = text.split("</think>", 1)[0] + "</think>"
                forced = forced_plan(plan, given)
                if forced is not None:
                    forcing += 1
                    if forcing > 16:
                        raise ValueError("the plan kept departing from the given values")
                    ids = self.encode(forced)
                    continue
                if o.get("reference_abc"):
                    plan = reference_plan(plan, o["caption"])
                elif o.get("lyrics"):
                    plan = respect_lead(plan, o["caption"])
                meta = parse_plan(plan)
                if requested:
                    duration = plan_duration(meta)
                else:
                    duration = max(MIN_AUTO_DURATION, min(plan_duration(meta), maximum))
            except (ValueError, TypeError) as e:
                attempt += 1
                log(f"plan attempt {attempt} failed: {e}")
                if attempt >= PLAN_ATTEMPTS:
                    raise RuntimeError(f"the language model wrote no usable plan in {PLAN_ATTEMPTS} attempts: {e}") from e
                ids, forcing = [], 0
                continue
            break
        duration = min(duration, maximum)
        if duration != plan_duration(meta):
            plan = replace_plan_duration(plan, duration)
            meta = parse_plan(plan)
        lyrics = (o.get("lyrics") or "").strip()
        condition = {
            "caption": meta.get("caption") or o["caption"].strip(),
            "lyrics": lyrics,
            "duration_seconds": duration,
            "bpm": meta.get("bpm"),
            "timesignature": meta.get("timesignature"),
            "keyscale": meta.get("keyscale"),
            "vocal_language": meta.get("language"),
        }
        self.lm.release()
        self.emit({"plan": {k: meta.get(k) for k in PLAN_FIELDS if k in meta}, "attempts": attempt + 1})
        return {"seed": seed, "user": user, "chat": chat, "abc": bool(o["abc"]), "plan": plan, "meta": meta,
                "condition": condition, "duration": duration, "music_limit": music_limit, "score": None, "reference_abc": o.get("reference_abc"),
                "timing": {"plan": round(time.time() - clock, 2)}, "plan_attempts": attempt + 1}

    def score(self, song):
        """The optional ABC score (section 5.3); sets the music prefix."""
        chat, plan = song["chat"], song["plan"]
        if song.get("reference_abc"):
            score = song["reference_abc"].rstrip() + "\n"
            prefix = self.encode(chat + plan + "\n<abc>\n" + score + "</abc>\n\n")
            if len(prefix) + song["music_limit"] > CONTEXT:
                raise ValueError("reference too long for the requested song; use a shorter excerpt")
            song["score"], song["prefix"] = score, prefix
            song["timing"]["score"] = 0.0
            self.emit({"score": score})
            return
        if not song["abc"]:
            song["prefix"] = self.encode(chat + plan + "\n\n")
            return
        clock = time.time()
        prefix = self.encode(chat + plan + "\n<abc>\n")
        self.prepare(len(prefix) + SCORE_LIMIT + 16, "abc")
        ids = []
        last = [0.0]

        def score_progress(token, count):
            if time.time() - last[0] > 0.25:
                last[0] = time.time()
                self.emit({"stage": "score", "tokens": count, "of": SCORE_LIMIT})

        reason, stop = self.sample("abc", prefix, ids, song["seed"], SCORE_LIMIT, score_progress)
        text = self.decode(ids)
        if stop == "</abc>" and "</abc>" in text and not text.endswith("</abc>"):
            text = text[: text.index("</abc>") + len("</abc>")]
        if stop != "</abc>" or not text.endswith("</abc>"):
            complete = completed_abc_prefix(text)
            if complete:
                log("the score was not closed; complete bars were kept")
                text = complete + "\n</abc>"
            else:
                log("the score has no complete bar; going on without one")
                text = None
        if text is not None:
            song["score"] = text[: -len("</abc>")]
            song["prefix"] = self.encode(chat + plan + "\n<abc>\n" + text + "\n\n")
            self.emit({"score": song["score"]})
        else:
            song["prefix"] = self.encode(chat_prompt(song["user"], False) + plan + "\n\n")
        self.lm.release()
        song["timing"]["score"] = round(time.time() - clock, 2)

    def music(self, song, on_code=None):
        """The music tokens. `on_code(codes)` is called after every music
        token with all codes so far (the caller may render windows then)."""
        clock = time.time()
        prefix = song["prefix"]
        limit = song["music_limit"]
        room = CONTEXT - len(prefix)
        if room < limit:
            # A long score leaves less of the context for music (risk R16).
            log(f"the context leaves room for {room / FRAME_RATE:.1f} s of music, not {limit / FRAME_RATE:.1f} s")
        self.prepare(len(prefix) + min(limit, room), "music")
        ids = []
        codes = []
        last = [0.0]

        def music_progress(token, count):
            if MUSIC_FIRST <= token <= MUSIC_LAST:
                codes.append(token - MUSIC_FIRST)
                if on_code is not None:
                    on_code(codes)
            if time.time() - last[0] > 0.25:
                last[0] = time.time()
                self.emit({"stage": "music", "step": count, "of": limit, "seconds": round(len(codes) / FRAME_RATE, 2)})

        reason, stop = self.sample("music", prefix, ids, song["seed"] + 1, limit, music_progress)
        if not codes:
            raise RuntimeError("the language model wrote no music")
        bad = [t for t in ids if not (MUSIC_FIRST <= t <= MUSIC_LAST or t in STOPS)]
        if bad:
            raise RuntimeError(f"the language model wrote {len(bad)} tokens outside the music range")
        self.emit({"stage": "music", "step": len(ids), "of": limit, "seconds": round(len(codes) / FRAME_RATE, 2)})
        log(f"music: {len(codes)} tokens ({len(codes) / FRAME_RATE:.1f} s), ended by {reason}, "
            f"{self.tokens_per_second:.1f} tokens/s, graph {self.graph}")
        self.lm.release()
        song["codes"] = codes
        song["ended"] = "stop" if reason == "stop" else "limit" if len(codes) >= limit else "context"
        song["timing"]["music"] = round(time.time() - clock, 2)
        song["lm_tokens_per_second"] = round(self.tokens_per_second, 1)
        return song

    def run(self, o):
        """All three stages in a row (the language model alone)."""
        song = self.plan(o)
        self.score(song)
        return self.music(song)


# ---------------------------------------------------------------- DiT conditions


def meta_text(value):
    if value is None or (isinstance(value, float) and math.isnan(value)):
        return "N/A"
    text = str(value).strip()
    return "N/A" if text in {"", "-1", "None", "none", "null", "N/A"} else text


def dit_language(planned, lyrics, fallback):
    """The DiT's language line (section 7.2): zxx without words, else the
    plan's first code, else the language the app sends (ours)."""
    words = re.sub(r"\[[^\]]*\]", " ", lyrics or "").strip()
    if not words:
        return "zxx"
    first = str(planned or "").split(",")[0].strip()
    if first and first not in ("unknown", "und", "zxx", "None", "none", "null", "N/A"):
        return first
    code = (fallback or "").strip()
    code = "nb" if code == "no" else code
    return code if code in DIT_LANGUAGES else "en"


def condition_texts(c, fallback_language):
    """The two texts the DiT's towers read (section 7.1)."""
    ts = meta_text(c.get("timesignature"))
    if ts != "N/A":
        ts = ts.replace("time signature", "").strip() or "N/A"
    metas = (
        f"- bpm: {meta_text(c.get('bpm'))}\n"
        f"- timesignature: {ts}\n"
        f"- keyscale: {meta_text(c.get('keyscale'))}\n"
        f"- duration: {math.ceil(c['duration_seconds'])} seconds\n"
    )
    prompt = (
        "# Instruction\nGenerate audio semantic tokens based on the given conditions:\n\n"
        f"# Caption\n{c['caption']}\n\n# Metas\n{metas}<|endoftext|>\n"
    )
    language = dit_language(c.get("vocal_language"), c["lyrics"], fallback_language)
    lyric = f"# Languages\n{language}\n\n# Lyric\n{c['lyrics']}<|endoftext|>\n"
    return prompt, lyric, language


# ---------------------------------------------------------------- DiT


class TextTower(Movable):
    """One of the DiT's two causal text towers (section 7.3): a 24-layer
    Qwen3.5 text model, hidden 1024, then its final norm. Its embedding
    table stays in the file; `encode` reads only the rows a text uses.
    Built on `device`, or into the HostCopy `place` (read ahead while the
    language model writes)."""

    WEIGHTS = ("layers", "norm")

    def __init__(self, st, prefix, device, place=None, cancelled=None):
        self.st = st
        self.table = prefix + ".embed_tokens.weight"
        st.info(self.table)
        where = place or device
        self.layers = []
        for i in range(24):
            if cancelled is not None and cancelled():
                raise Cancelled()
            self.layers.append(layer_weights(st, f"{prefix}.transformer.layers.{i}.", layer_kind(i), 1024, 3584, where))
        self.norm = st.get(prefix + ".norm.weight", (1024,), "BF16", where, act_to())
        self.device = device

    def encode(self, ids):
        unique = sorted(set(ids))
        rows = self.st.rows(self.table, unique, (248320, 1024), "BF16").to(self.device, ACT)
        where = {t: i for i, t in enumerate(unique)}
        x = rows[torch.tensor([where[t] for t in ids], device=self.device)]
        cos, sin = rope_tables(torch.arange(len(ids), device=self.device))
        for w in self.layers:
            x = layer_sequence(w, x, cos, sin, causal=True)
        return norm1p(x, self.norm)


def euler_times(steps, shift):
    u = torch.linspace(1.0, 0.0, steps + 1)
    return (shift * u / (1 + (shift - 1) * u)).to(torch.float32)


def adams_bashforth_weights(nodes, start, end):
    """Weights of the polynomial through (nodes, f) integrated over
    [end, start], by two-point Gauss-Legendre (section 9.2)."""
    middle, half = (start + end) / 2, (start - end) / 2
    points = (middle - half / math.sqrt(3), middle + half / math.sqrt(3))

    def basis(j, x):
        value = 1.0
        for i, node in enumerate(nodes):
            if i != j:
                value *= (x - node) / (nodes[j] - node)
        return value

    return [sum(basis(j, x) for x in points) / 2 for j in range(len(nodes))]


def ab3_sample(predict, noise, times, on_eval=None):
    """Adams-Bashforth 3 on the (x0, eps) pair from t = 1 to 0, with an
    explicit-midpoint first step (section 9.2). float32 throughout."""
    x0 = torch.zeros_like(noise)
    eps = noise
    history = []
    for index in range(len(times) - 1):
        t = float(times[index])
        h = t - float(times[index + 1])
        state = (1 - t) * x0 + t * eps
        v = predict(x0, eps, t).to(torch.float32)
        if on_eval:
            on_eval()
        history = [(t, v)] + history[:2]
        if index == 0:
            inc = predict(state - t * v, state + (1 - t) * v, t - h / 2).to(torch.float32)
            if on_eval:
                on_eval()
        else:
            weights = adams_bashforth_weights([node for node, _ in history], t, t - h)
            inc = sum(wt * val for wt, (_, val) in zip(weights, history))
        x0 = state - t * inc
        eps = state + (1 - t) * inc
    return x0


MASK32 = 0xFFFFFFFF


def threefry_pairs(x, y, k0, k1):
    """Threefry2x32-20 on counter pairs (x, y) with key (k0, k1), in int64
    with 32-bit masks (section 9.4; Random123's algorithm)."""
    ks = (k0, k1, k0 ^ k1 ^ 0x1BD11BDA)
    x = (x + k0) & MASK32
    y = (y + k1) & MASK32
    rotations = ((13, 15, 26, 6), (17, 29, 16, 24))
    for block in range(5):
        for r in rotations[block % 2]:
            x = (x + y) & MASK32
            y = x ^ (((y << r) | (y >> (32 - r))) & MASK32)
        x = (x + ks[(block + 1) % 3]) & MASK32
        y = (y + ((ks[(block + 2) % 3] + block + 1) & MASK32)) & MASK32
    return x, y


def seeded_noise(rows, seed):
    """MLX's float32 normal noise for a seed, [rows, 128], on the CPU
    (section 9.4): Threefry2x32 over the split counter, then
    erfinv(2u - U) * sqrt(2)."""
    n = rows * 128
    half = n // 2
    seed = int(seed)
    counter = torch.arange(n, dtype=torch.int64)
    x, y = threefry_pairs(counter[:half], counter[half:], (seed >> 32) & MASK32, seed & MASK32)
    u = torch.cat([x, y]).to(torch.float32) * (2.0 ** -32)
    upper = torch.tensor(1.0 - 2.0 ** -24, dtype=torch.float32)
    u = torch.minimum(u, upper) * 2 - upper
    return (torch.erfinv(u) * (2 ** 0.5)).reshape(rows, 128)


class FlashDiT(Movable):
    """The DiT flow model (section 8): music codes, text conditions and the
    flow state in, the velocity of 128 latent channels per frame out.
    Built on `device`, or into the HostCopy `place`; `quant` "int8" keeps
    the layers' Linear weights as `Int8Linear` (the 6 GB tier)."""

    WEIGHTS = ("layers", "final_norm", "music_embed", "music_proj", "mask_embed", "time_embed", "target", "src", "proj_in",
               "proj_out", "prompt_proj", "lyric_proj", "t_mlp", "flow_head", "null_token", "silence")

    def __init__(self, folder, device, st=None, place=None, quant="bf16", cancelled=None):
        cfg = json.load(open(os.path.join(folder, "config.json"), encoding="utf-8"))
        if cfg.get("patch_size") != 1 or cfg["tower"].get("hidden_size") != 2048 or cfg["text_tower"].get("hidden_size") != 1024:
            raise ModelError("unexpected DiT configuration")
        if quant not in ("bf16", "int8"):
            raise ValueError("the DiT runs in bf16 or int8")
        self.shift = float(cfg["sampler"]["shift"])
        self.device = device
        self.quant = quant
        st = st or SafeTensors(os.path.join(folder, "weights.safetensors"))
        self.st = st
        where = place or device

        def get(name, shape, dtype="BF16", lin=False, shaped=None):
            to = (weight_to() if lin else act_to()) if dtype == "BF16" else None
            if shaped is None:
                return st.get(name, shape, dtype, where, to)
            t = shaped(st.get(name, shape, dtype)).contiguous()
            return put(t if to is None else t.to(to), where)

        int8 = None
        if quant == "int8":
            # Quantised where the weight is going: on the card when loading
            # straight to it, on the host when read ahead into a HostCopy.
            work = device if place is None else "cpu"

            def int8(name, out, inp):
                return Int8Linear(st.get(name + ".weight", (out, inp), "BF16", work)).mapped(lambda t: put(t, where))

        self.layers = []
        for i in range(24):
            if cancelled is not None and cancelled():
                raise Cancelled()
            self.layers.append(layer_weights(st, f"model.transformer.layers.{i}.", layer_kind(i), 2048, 6144, where, refiner=i >= 18, linear=int8))
        self.final_norm = get("model.final_norm.weight", (2048,))
        self.music_embed = get("model.embeddings.ace_music_token_embed.weight", (32768, 512))
        self.music_proj = get("model.embeddings.ace_music_token_proj.weight", (2048, 512), lin=True)
        self.mask_embed = get("model.embeddings.mask_embed.weight", (2, 2048))
        self.time_embed = get("model.embeddings.time_embed.weight", (4096, 2048))
        self.target = (get("model.target_proj.weight", (2048, 128), lin=True), get("model.target_proj.bias", (2048,)))
        self.src = (get("model.src_proj.weight", (2048, 128), lin=True), get("model.src_proj.bias", (2048,)))
        self.proj_in = (get("model.proj_in.weight", (2048, 8192, 1), lin=True, shaped=lambda t: t[:, :, 0]), get("model.proj_in.bias", (2048,)))
        # A ConvTranspose1d weight [in, out, 1]: applied as x @ W.
        self.proj_out = (get("model.proj_out.weight", (2048, 2048, 1), lin=True, shaped=lambda t: t[:, :, 0].t()), get("model.proj_out.bias", (2048,)))
        self.prompt_proj = (get("model.prompt_proj.weight", (2048, 1024), lin=True), get("model.prompt_proj.bias", (2048,)))
        self.lyric_proj = (get("model.lyric_proj.weight", (2048, 1024), lin=True), get("model.lyric_proj.bias", (2048,)))
        self.t_mlp = (get("model.t_embed.mlp.0.weight", (2048, 256), lin=True), get("model.t_embed.mlp.0.bias", (2048,)),
                      get("model.t_embed.mlp.2.weight", (2048, 2048), lin=True), get("model.t_embed.mlp.2.bias", (2048,)))
        self.flow_head = (get("model.flow_head.weight", (128, 2048), lin=True), get("model.flow_head.bias", (128,)))
        self.null_token = get("model.vocal_ref_encoder.null_token", (1, 1, 2048), shaped=lambda t: t.view(1, 2048))
        self.silence = get("silence_latents", (1, 10000, 128), "F32", shaped=lambda t: t[0])
        # Used only with guidance above 1, which this recipe never uses.
        st.get("prompt_null_emb", (1, 1024))
        st.get("lyrics_null_emb", (1, 1024))
        self.cond = None
        self.rope = {}

    def moved(self):
        self.cond = None
        self.rope = {}

    def set_condition(self, prompt, lyric):
        """Project the encoded texts once per song (they do not change
        between steps or windows); again after each move to the card."""
        self.cond = (linear(prompt, *self.prompt_proj), linear(lyric, *self.lyric_proj))

    def t_embed(self, t):
        freqs = torch.exp(-torch.log(torch.tensor(10000.0)) * torch.arange(128, dtype=torch.float32) / 128).to(self.device)
        args = torch.tensor([t], dtype=torch.float32, device=self.device)[:, None] * freqs[None]
        e = torch.cat([torch.cos(args), torch.sin(args)], dim=-1).to(torch.bfloat16).to(ACT)
        w0, b0, w2, b2 = self.t_mlp
        return linear(F.silu(linear(e, w0, b0)), w2, b2)

    def forward(self, value, source, chunk_mask, codes, t):
        frames = value.shape[0]
        pos = torch.arange(frames, device=self.device)
        marks = torch.where(pos % 5 == 0, (pos // 5 + 1).clamp_max(self.time_embed.shape[0] - 1), 0)
        a = torch.cat([
            linear(value.to(torch.bfloat16).to(ACT), *self.target),
            linear(source.to(torch.bfloat16).to(ACT), *self.src),
            self.mask_embed[chunk_mask],
            self.time_embed[marks],
        ], dim=-1)
        audio = linear(a, *self.proj_in) + linear(self.music_embed[codes], self.music_proj)
        prompt_h, lyric_h = self.cond
        h = torch.cat([prompt_h, lyric_h, self.null_token, self.t_embed(t), audio])
        n = h.shape[0]
        start = n - frames
        if n not in self.rope:
            self.rope = {n: rope_tables(torch.arange(n, device=self.device))}
        cos, sin = self.rope[n]
        for i, w in enumerate(self.layers):
            reverse = i % 2 == 1 and w["kind"] == "gdn"
            h = layer_sequence(w, h, cos, sin, causal=False, reverse=reverse, audio_start=start if i >= 18 else None)
        out = norm1p(h[start:], self.final_norm)
        out = linear(out, *self.proj_out)
        return linear(out, *self.flow_head).float()

    def generate(self, codes, reference, redo, seed, whole=False, on_eval=None):
        """Latents [F, 128] for the codes of one window (or the whole song)
        with the first `len(reference) - redo` rows locked to `reference`
        (section 9.3)."""
        dev = self.device
        frames = len(codes)
        reference = reference.to(dev, torch.float32)
        if reference.ndim != 2 or reference.shape[1] != 128 or not 0 <= redo <= len(reference) < frames:
            raise ValueError("invalid reference or overlap for a DiT window")
        if not whole and frames > WINDOW_FRAMES:
            raise ValueError("more music tokens than one window")
        padded = frames + (frames % 2 if whole else 0)
        source = self.silence.repeat(math.ceil(padded / self.silence.shape[0]), 1)[:padded]
        codes_t = torch.tensor(codes, dtype=torch.long, device=dev)
        codes_t = torch.cat([codes_t, codes_t[-1:].expand(padded - frames)])
        noise = seeded_noise(frames if whole else WINDOW_FRAMES, seed)[:frames].to(dev)
        initial = torch.cat([noise, source[frames:]])
        mask = torch.arange(padded, device=dev) < frames
        chunk_mask = mask.long()
        locked = len(reference) - redo

        def velocity(x0, eps, t):
            state = (1 - t) * x0 + t * eps
            if locked:
                state[:locked] = (1 - t) * reference[:locked] + t * noise[:locked]
            value = torch.where(mask[:, None], state, source)
            return self.forward(value, source, chunk_mask, codes_t, t)

        result = ab3_sample(velocity, initial, euler_times(DIT_STEPS, self.shift), on_eval)[:frames]
        result[:locked] = reference[:locked]
        if redo:
            blend = torch.linspace(0, 1, redo, device=dev)[:, None]
            result[locked:len(reference)] = torch.lerp(reference[locked:], result[locked:len(reference)], blend)
        if not bool(torch.isfinite(result).all()):
            raise RuntimeError("the DiT produced non-finite latents")
        return result


# ---------------------------------------------------------------- audio decoder


class SpectralDecoder(Movable):
    """The EAR_VAE2 spectral decoder (section 11): latents [T, 128] at 25 per
    second to left and right complex spectra, then an inverse STFT (4096,
    hop 480) to 48 kHz stereo. The network runs in float16 on the GPU (the
    weights are converted on the host before upload), the iSTFT in float32.
    Built on `device`, or into the HostCopy `place`."""

    WEIGHTS = ("bottleneck", "pre_split", "stream", "output", "window")

    # (in, out, stride (time, freq), frequency bins at the input)
    STREAM = [(1024, 1024, (2, 2), 8), (1024, 512, (2, 2), 16), (512, 512, (1, 2), 32), (512, 512, (1, 2), 64),
              (512, 256, (1, 4), 128), (256, 256, (1, 2), 512), (256, 128, (1, 2), 1024)]

    def __init__(self, folder, device, place=None, cancelled=None):
        cfg = json.load(open(os.path.join(folder, "config.json"), encoding="utf-8"))
        want = {"width": 128, "latent_channels": 128, "fft_size": 4096, "hop_size": 480, "samples_per_latent": 1920, "chunk_frames": 128, "chunk_overlap": 32}
        for key, value in want.items():
            if cfg.get(key) != value:
                raise ModelError(f"decoder config: {key} is {cfg.get(key)}, expected {value}")
        self.device = device
        self.dtype = torch.float32 if device == "cpu" else torch.float16
        self.chunk, self.overlap = cfg["chunk_frames"], cfg["chunk_overlap"]
        st = SafeTensors(os.path.join(folder, "weights.safetensors"))
        where = place or device

        def get(name, shape, layout=None):
            if cancelled is not None and cancelled():
                raise Cancelled()
            t = st.get(name, shape, "F32")
            if layout == "conv":  # stored [out, kh, kw, in]
                t = t.permute(0, 3, 1, 2)
            elif layout == "transposed":  # to [in, out, kh, kw]
                t = t.permute(3, 0, 1, 2)
            return put(t.contiguous().to(self.dtype), where)

        def snake(prefix, n):
            return (get(prefix + ".alpha", (n,)), get(prefix + ".inverse_beta", (n,)))

        b = "bottleneck_block."
        self.bottleneck = {
            "act": snake(b + "act", 128), "act2": snake(b + "act2", 8192),
            "conv1": (get(b + "conv1.weight", (8192, 128))[:, :, None], get(b + "conv1.bias", (8192,))),
            "conv2": (get(b + "conv2.weight", (8192, 8192))[:, :, None], get(b + "conv2.bias", (8192,))),
            "shortcut": (get(b + "shortcut.weight", (8192, 128))[:, :, None], get(b + "shortcut.bias", (8192,))),
        }

        def block(prefix, cin, cout, stride, bins):
            k = tuple(max(3, 2 * s) for s in stride)
            return {
                "stride": stride,
                "pad": tuple((kk - s) // 2 for kk, s in zip(k, stride)),
                "act": snake(prefix + "act", bins),
                "conv1": (get(prefix + "conv1.weight", (cout, 3, 3, cin), "conv"), get(prefix + "conv1.bias", (cout,))),
                "proj": (get(prefix + "projection.weight", (cout, cin))[:, :, None, None], get(prefix + "projection.bias", (cout,))),
                "up": (get(prefix + "transposed_conv.weight", (cout, k[0], k[1], cout), "transposed"), get(prefix + "transposed_conv.bias", (cout,))),
            }

        self.pre_split = block("pre_split_block.", 1024, 2048, (1, 1), 8)
        self.stream = [block(f"decoder_stream.{i}.", *spec) for i, spec in enumerate(self.STREAM)]
        self.output = (get("output_conv.weight", (2, 7, 7, 128), "conv"), get("output_conv.bias", (2,)))
        st.require_all_used()
        st.close()
        self.window = put(torch.hann_window(4096), where)

    @staticmethod
    def snake(x, act, shape):
        """x + sin(alpha x)^2 / beta, in one new tensor (the sine is taken in
        place of the product: the same values, one buffer fewer)."""
        alpha, inverse_beta = act[0].view(shape), act[1].view(shape)
        y = torch.mul(x, alpha).sin_()
        return y.mul_(y).mul_(inverse_beta).add_(x)

    def run_block(self, b, held):
        """One decoder block. `held` is a one-item list with the block's
        input, which is taken out of it, so that the input is freed as soon
        as the block no longer needs it: the decoder's peak is in its last
        blocks, where each of these tensors is 128-256 MiB per chunk. The
        values are the same as computing it in the plain way (same
        operations, same order; the sum is formed in place)."""
        x = held.pop()
        short = F.conv2d(x, *b["proj"])
        if b["stride"] != (1, 1):
            short = F.interpolate(short, scale_factor=b["stride"], mode="nearest")
        y = self.snake(x, b["act"], (1, 1, 1, -1))
        del x
        x = F.conv2d(y, *b["conv1"], padding=1)
        del y
        y = self.snake(x, b["act"], (1, 1, 1, -1))
        del x
        x = F.conv_transpose2d(y, *b["up"], stride=b["stride"], padding=b["pad"])
        del y
        if x.shape[2:] != short.shape[2:]:
            t0 = (x.shape[2] - short.shape[2]) // 2
            f0 = (x.shape[3] - short.shape[3]) // 2
            x = x[:, :, t0:t0 + short.shape[2], f0:f0 + short.shape[3]]
        return short.add_(x)

    def network(self, z):
        """z [1, 128, T] -> (left, right) each [1, 2, 4T, 2048] (real, imag)."""
        bn = self.bottleneck
        s = F.conv1d(z, *bn["shortcut"])
        y = F.conv1d(self.snake(z, bn["act"], (1, -1, 1)), *bn["conv1"])
        y = F.conv1d(self.snake(y, bn["act2"], (1, -1, 1)), *bn["conv2"])
        z = y + s
        frames = z.shape[-1]
        z = z.reshape(1, 1024, 8, frames).permute(0, 1, 3, 2)
        z = self.run_block(self.pre_split, [z])
        out = []
        for side in (0, 1024):
            held = [z[:, side:side + 1024]]
            for b in self.stream:
                held = [self.run_block(b, held)]
            out.append(F.conv2d(held.pop(), *self.output, padding=3))
        return out

    def decode_chunk(self, latent):
        """latent [T, 128] float32 -> [T * 1920, 2] float32."""
        frames = latent.shape[0]
        sides = self.network(latent.t()[None].to(self.dtype))
        waves = []
        for side in sides:
            side = side.float()
            spec = torch.complex(side[:, 0], side[:, 1]).transpose(1, 2)
            spec = F.pad(spec, (0, 0, 0, 1))  # the head leaves out the Nyquist bin
            wav = torch.istft(spec, n_fft=4096, hop_length=480, win_length=4096, window=self.window, center=True,
                              length=frames * SAMPLES_PER_FRAME + 240, onesided=True)
            waves.append(wav[0, : frames * SAMPLES_PER_FRAME])
        return torch.stack(waves, dim=1)

    def chunks(self, total, start_sample=0):
        """The chunks [start, end) that must be decoded to give samples from
        `start_sample` on, with the sample range each one owns."""
        last = max(0, total - self.chunk)
        starts = list(range(0, last, self.chunk - self.overlap)) + [last]
        position = start_sample
        plan = []
        for start in starts:
            end = min(total, start + self.chunk)
            stable_end = end if start == last else end - self.overlap // 2
            if stable_end * SAMPLES_PER_FRAME <= position:
                continue
            plan.append((start, end, position, stable_end * SAMPLES_PER_FRAME))
            position = stable_end * SAMPLES_PER_FRAME
        return plan

    def pieces(self, latent, start_sample=0, cancelled=None):
        """Samples [start_sample, T * 1920) of a window's latents, one
        chunk's owned samples at a time, [n, 2] float32 on the CPU. Each chunk
        is decoded on its own and owns its samples up to 16 frames before its
        end; no crossfade (section 11.3)."""
        latent = latent.to(self.device, torch.float32)
        total = latent.shape[0]
        if not 0 <= start_sample <= total * SAMPLES_PER_FRAME:
            raise ValueError("start sample outside the window")
        for start, end, begin, until in self.chunks(total, start_sample):
            if cancelled and cancelled():
                raise Cancelled()
            audio = self.decode_chunk(latent[start:end])
            piece = audio[begin - start * SAMPLES_PER_FRAME: until - start * SAMPLES_PER_FRAME].cpu()
            if not bool(torch.isfinite(piece).all()):
                raise RuntimeError("the decoder produced non-finite audio")
            yield piece

    def decode(self, latent, start_sample=0, cancelled=None):
        """All of `pieces` at once."""
        out = list(self.pieces(latent, start_sample, cancelled))
        return torch.cat(out) if out else torch.empty(0, 2)


# ---------------------------------------------------------------- timeline


class Window:
    def __init__(self, start, end, overlap, redo, final):
        self.start, self.end, self.overlap, self.redo, self.final = start, end, overlap, redo, final

    @property
    def locked(self):
        return self.overlap - self.redo

    @property
    def stable_pcm_end(self):
        frames = self.end if self.final else max(0, self.end - WINDOW_CONTEXT)
        return frames * SAMPLES_PER_FRAME

    def __repr__(self):
        return f"Window({self.start}, {self.end}, overlap={self.overlap}, redo={self.redo}, final={self.final})"


class Timeline:
    """Fixed 768-frame windows over the music tokens, each re-rendering the
    last 256 frames of the one before (240 locked, 16 redone), joined by a
    linear crossfade over the overlap (section 10).

    A window's audio can be fed in pieces as the decoder finishes them
    (`begin`, `feed`, `end`): every sample is published as soon as it is
    final, so the first 4.48 s of a song are out after one decoder chunk
    (the "first packet" of section 10.2). `accept` does the same in one go."""

    def __init__(self, redo=REDO):
        self.redo = redo
        self.latent = torch.empty(0, 128)
        self.committed = 0
        self.pending = torch.empty(0, 2)
        self.open = None

    def next_window(self, available, closed):
        previous = self.latent.shape[0]
        if available <= previous:
            return None
        overlap = min(previous, WINDOW_CONTEXT)
        target = previous - overlap + WINDOW_FRAMES
        if not closed and available < target:
            return None
        end = min(available, target)
        return Window(previous - overlap, end, overlap, min(overlap, self.redo), closed and end == available)

    def reference(self, w):
        return self.latent[w.start: w.start + w.overlap].clone()

    def begin(self, w, pcm_start=0):
        """Start taking window `w`'s audio, which will arrive from sample
        `pcm_start` of the window on."""
        if self.latent.shape[0] != w.start + w.overlap:
            raise ValueError("stale DiT window")
        base = w.start * SAMPLES_PER_FRAME
        offset = self.committed - base
        if not 0 <= pcm_start <= offset <= (w.end - w.start) * SAMPLES_PER_FRAME:
            raise ValueError("a window's audio does not reach the next sample")
        fade = min(self.pending.shape[0], w.end * SAMPLES_PER_FRAME - self.committed)
        self.open = {"w": w, "at": base + pcm_start, "start": self.committed, "fade": fade,
                     "weight": torch.linspace(0, 1, fade, dtype=torch.float32)[:, None] if fade else None, "rest": []}

    def feed(self, piece):
        """The window's next decoded samples [n, 2]; returns (first sample,
        samples now final), possibly empty."""
        o = self.open
        a = o["at"]
        o["at"] += piece.shape[0]
        if not bool(torch.isfinite(piece).all()):
            raise ValueError("non-finite audio")
        if a < o["start"]:  # audio before the next sample is already out
            piece = piece[min(o["start"] - a, piece.shape[0]):]
            a = o["start"]
        if not piece.shape[0]:
            return self.committed, piece
        lo, hi = a - o["start"], a - o["start"] + piece.shape[0]
        if lo < o["fade"]:
            piece = piece.clone()
            top = min(hi, o["fade"])
            weight = o["weight"][lo:top]
            piece[: top - lo] = (1 - weight) * self.pending[lo:top] + weight * piece[: top - lo]
        stable = o["w"].stable_pcm_end
        count = max(0, min(piece.shape[0], stable - a))
        if count < piece.shape[0]:
            o["rest"].append(piece[count:])
        if not count:
            return self.committed, piece[:0]
        if a != self.committed:
            raise ValueError("a window's audio arrived out of order")
        begin = self.committed
        self.committed += count
        return begin, piece[:count]

    def end(self, latent):
        """The window is complete: check and keep its latents."""
        o = self.open
        w = o["w"]
        length = w.end - w.start
        if o["at"] != w.end * SAMPLES_PER_FRAME:
            raise ValueError("a window's audio is incomplete")
        if tuple(latent.shape) != (length, 128) or not bool(torch.isfinite(latent).all()):
            raise ValueError("a window's latents are invalid")
        if not torch.equal(latent[: w.locked], self.reference(w)[: w.locked]):
            raise ValueError("the locked frames of a window changed")
        self.pending = torch.cat(o["rest"]) if o["rest"] else torch.empty(0, 2)
        self.latent = torch.cat([self.latent[: w.start], latent.float()])
        self.open = None

    def accept(self, w, latent, pcm, pcm_start=0):
        """A whole window at once: (first sample, samples now final)."""
        if tuple(pcm.shape) != ((w.end - w.start) * SAMPLES_PER_FRAME - pcm_start, 2):
            raise ValueError("a window's audio has the wrong size")
        self.begin(w, pcm_start)
        out = self.feed(pcm)
        self.end(latent)
        return out

    def finish(self):
        begin, pcm = self.committed, self.pending
        self.committed += pcm.shape[0]
        self.pending = torch.empty(0, 2)
        return begin, pcm


def window_plan(frames, closed=True):
    """The windows a song of `frames` music tokens is rendered in."""
    t = Timeline()
    out = []
    while True:
        w = t.next_window(frames, closed)
        if w is None:
            return out
        out.append(w)
        t.latent = torch.zeros(w.end, 128)


# ---------------------------------------------------------------- output limiter

# [ours] The published audio (stream and file alike) never goes above this
# sample peak. -1 dBFS leaves room for the inter-sample peaks of later lossy
# encoding. A request may ask for another ceiling (`ceiling_db`) or turn the
# limiter off (`limiter: false`: the file scaled to a
# peak of 1.0 after the fact and the stream left as it was).
CEILING_DB = -1.0
LIMIT_LOOKAHEAD = 240  # samples (5 ms at 48 kHz): the gain is down before the peak arrives
LIMIT_RELEASE = 0.12  # seconds: time constant of the gain's return to 1


class Limiter:
    """A look-ahead peak limiter on the published audio, so neither the
    stream nor the file clips and both are the same samples.

    Linked stereo, in float64. `need` is the attenuation a sample needs to
    stay at the ceiling (1 - ceiling / peak, or 0). Its maximum over the W
    samples up to each position, averaged over the W positions from each
    sample on, is never below the sample's own need, so the gain falls in a
    straight line over W samples ahead of a peak (no distortion from a hard
    attack); then the attenuation decays exponentially (release). A sample
    that needs nothing near nothing passes through unchanged, bit for bit.

    Audio comes out W - 1 samples late; `flush` gives the rest at the end.
    Every value is computed from absolute sample positions (the release in
    the log domain as a running maximum), so the result does not depend on
    how the audio is cut into pieces."""

    def __init__(self, ceiling_db=CEILING_DB, lookahead=LIMIT_LOOKAHEAD, release=LIMIT_RELEASE, rate=SAMPLE_RATE):
        self.ceiling = 10 ** (float(ceiling_db) / 20)
        if not 0 < self.ceiling <= 1.0:
            raise ValueError("the limiter's ceiling must be between -60 and 0 dBFS")
        self.w = int(lookahead)
        self.log_r = -1.0 / (float(release) * rate)
        self.x = torch.empty(0, 2)  # input not yet given out, from sample `at`
        self.need = torch.zeros(self.w - 1, dtype=torch.float64)  # needs from `at - w + 1` on
        self.at = 0  # absolute index of the next output sample
        self.best = -math.inf  # running max of log(depth) - j * log_r
        self.peak_in = 0.0
        self.deepest = 0.0
        self.limited = 0

    def push(self, piece):
        """Take [n, 2] float32 samples; return the samples now final."""
        piece = piece.float()
        if piece.shape[0]:
            peak = piece.abs().amax(1).double()
            self.peak_in = max(self.peak_in, float(peak.max()))
            need = torch.clamp(1.0 - self.ceiling / torch.clamp(peak, min=1e-30), min=0.0)
            self.x = torch.cat([self.x, piece])
            self.need = torch.cat([self.need, need])
        return self._emit(self.x.shape[0] - (self.w - 1))

    def flush(self):
        """The last W - 1 samples (nothing more comes, so nothing more is needed)."""
        self.need = torch.cat([self.need, torch.zeros(self.w - 1, dtype=torch.float64)])
        return self._emit(self.x.shape[0])

    def _emit(self, count):
        if count <= 0:
            return torch.empty(0, 2)
        w = self.w
        # need covers [at - w + 1, at + count + w - 1); M covers [at, at + count + w - 1).
        span = self.need[: count + 2 * (w - 1)]
        held = F.max_pool1d(span[None, None], w, 1)[0, 0]
        depth = F.avg_pool1d(held[None, None], w, 1)[0, 0][:count]
        index = torch.arange(self.at, self.at + count, dtype=torch.float64)
        level = torch.log(depth) - index * self.log_r
        level = torch.cummax(torch.cat([torch.tensor([self.best], dtype=torch.float64), level]), 0).values[1:]
        self.best = float(level[-1])
        depth = torch.exp(level + index * self.log_r).clamp(0.0, 1.0)
        # The release ends below 1e-6 (-0.00001 dB): from there samples pass
        # unchanged again, instead of an endless inaudible tail.
        depth = torch.where(depth < 1e-6, torch.zeros_like(depth), depth)
        gain = (1.0 - depth)
        out = (self.x[:count].double() * gain[:, None]).float()
        hit = depth > 0
        if bool(hit.any()):
            self.limited += int(hit.sum())
            self.deepest = max(self.deepest, float(depth.max()))
        self.x = self.x[count:]
        self.need = self.need[count:]
        self.at += count
        return out

    def report(self):
        """What the limiter did, for the `done` message."""
        return {"ceiling_db": round(20 * math.log10(self.ceiling), 2),
                "peak_in_db": round(20 * math.log10(self.peak_in), 2) if self.peak_in > 0 else None,
                "reduction_db": round(20 * math.log10(1.0 - self.deepest), 2) if self.deepest < 1 else None,
                "limited_seconds": round(self.limited / SAMPLE_RATE, 2)}


# ---------------------------------------------------------------- the song


def write_wav(path, audio):
    """32-bit float WAV from [samples, channels] audio, written through a
    .part file so a cancelled or failed song leaves nothing behind."""
    import ctypes

    data = audio.float().cpu().contiguous()
    raw = ctypes.string_at(data.data_ptr(), data.numel() * 4)
    channels = data.shape[1]
    fmt = struct.pack("<HHIIHHH", 3, channels, SAMPLE_RATE, SAMPLE_RATE * 4 * channels, 4 * channels, 32, 0)
    fact = struct.pack("<I", data.shape[0])
    tmp = path + ".part"
    with open(tmp, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", 4 + 8 + len(fmt) + 8 + len(fact) + 8 + len(raw)) + b"WAVE")
        f.write(b"fmt " + struct.pack("<I", len(fmt)) + fmt)
        f.write(b"fact" + struct.pack("<I", len(fact)) + fact)
        f.write(b"data" + struct.pack("<I", len(raw)) + raw)
    os.replace(tmp, path)


def options_from(spec, precisions):
    """The request as the song writer needs it, checked and with defaults.
    Accepts the song request fields (caption, lyrics, instrumental,
    language, duration, bpm, key, time_signature, seed) and Flash's own
    (abc, loop_depth, precision, render, stream). An empty `precision` or
    `render` is chosen by the composer for this GPU."""
    caption = str(spec.get("caption") or "").strip()
    if not caption:
        raise ValueError("the description is empty")
    lyrics = "" if spec.get("instrumental") else str(spec.get("lyrics") or "").strip()
    if len(caption) + len(lyrics) > 4096:
        raise ValueError("the description and lyrics are longer than 4096 characters together")
    duration = float(spec.get("duration") or 0)
    if not math.isfinite(duration) or duration < 0:
        raise ValueError("the duration must be a positive number of seconds or 0 for automatic")
    if duration:
        duration = max(1.0, min(MAX_DURATION, duration))
    bpm = spec.get("bpm")
    if bpm is not None:
        bpm = float(bpm)
        bpm = int(bpm) if bpm.is_integer() else bpm
        if not 1 <= bpm <= 300:
            raise ValueError("the tempo must be between 1 and 300 BPM")
    key = str(spec.get("key") or spec.get("keyscale") or "").strip() or None
    metre = str(spec.get("time_signature") or spec.get("timesignature") or "").strip() or None
    seed = spec.get("seed")
    if seed is None or int(seed) < 0:
        seed = int.from_bytes(os.urandom(4), "little")
    precision = spec.get("precision") or None
    if precision is not None and precision not in precisions:
        raise FileNotFoundError(f"the {precision} language model is not installed")
    depth = int(spec.get("loop_depth") or 0) or None
    if depth is not None and depth not in (1, 2, 3):
        raise ValueError("loop depth must be 1, 2 or 3")
    render = spec.get("render") or None
    if render not in (None, "live", "staged", "whole"):
        raise ValueError("render must be live, staged or whole")
    memory = spec.get("memory") or None
    if memory not in (None, "resident", "swap"):
        raise ValueError("memory must be resident or swap")
    reference = spec.get("reference_abc")
    if reference is not None:
        if (not isinstance(reference, str) or len(reference) > 32768
                or not reference.startswith("X:1\n") or not reference.rstrip().endswith("|")
                or not reference.isascii() or any(ch in reference for ch in "<>\x00\r")
                or "\nK:" not in reference or "\nV:" not in reference):
            raise ValueError("invalid reference score")
    ceiling = spec.get("ceiling_db")
    ceiling = CEILING_DB if ceiling is None else float(ceiling)
    if not -60.0 <= ceiling <= 0.0:
        raise ValueError("the ceiling must be between -60 and 0 dBFS")
    return {
        "caption": caption, "lyrics": lyrics, "abc": bool(reference or spec.get("abc", False)), "reference_abc": reference, "duration": duration,
        "bpm": bpm, "keyscale": key, "timesignature": metre, "seed": int(seed),
        "language": str(spec.get("language") or ""), "precision": precision, "loop_depth": depth,
        "render": render, "stream": bool(spec.get("stream", False)), "memory": memory,
        "limiter": bool(spec.get("limiter", True)), "ceiling_db": ceiling,
    }


# ---------------------------------------------------------------- hardware tiers

# GPU memory, in GiB as PyTorch allocates it: the weights of each part (from
# the tensor sizes) and the largest working memory of its use (measured
# on an RTX 5070 Laptop). The plan below
# uses them only to choose; every load still checks the free memory.
DIT_GIB = {"bf16": 2.75, "int8": 1.75}
LM_MUSIC_GIB = {"int4": 1.3, "other": 3.0}  # the language model during the music stage
DECODER_GIB = 0.36
DIFFUSION_GIB = 0.7  # one window's 16 evaluations
DECODE_GIB = 1.2  # one 128-frame decoder chunk
TOWER_GIB = 1.4  # a text tower and its encoding
MARGIN_GIB = 0.4
# The CUDA context and libraries, which take card memory outside PyTorch's
# allocator: counted when a smaller card is emulated (AMS_FLASH_VRAM_GB).
CONTEXT_GIB = 0.5
# Card memory left to the desktop and other programs: the worker plans to
# stay this far below the card (the 8 GB tier peaks near 5 GiB).
DESKTOP_GIB = 1.0

# [ours] The tiers. `lm`: the language model's weights
# and engine; `dit`: the DiT's weights; `render`: live (windows rendered
# while the song is written) or staged (after it); `memory`: resident (every
# part stays on the card while the song needs it) or swap (the DiT and the
# decoder take turns on the card from page-locked host copies).
TIERS = {
    "12gb": {"lm": "int4", "dit": "bf16", "render": "live", "memory": "resident", "min_gib": 11.0},
    "8gb": {"lm": "int4", "dit": "bf16", "render": "live", "memory": "swap", "min_gib": 7.0},
    "6gb": {"lm": "int4", "dit": "int8", "render": "live", "memory": "swap", "min_gib": 5.3},
    "4gb": {"lm": "int4", "dit": "int8", "render": "staged", "memory": "swap", "min_gib": 3.5},
}
# Below the 4 GB tier songs are refused. The 6 GB and 4 GB tiers are planned
# from the sizes above and not yet run end to end.
SMALLEST_GIB = TIERS["4gb"]["min_gib"]


def song_dit(tier, budget, render=None, memory=None):
    """Choose once before read-ahead. A busy 8/12 GB GPU may have less
    free memory than even one full-precision diffusion window requires.
    Preserve the user's explicit render and memory requests."""
    normal = tier.get("dit") or "bf16"
    threshold = DIT_GIB["bf16"] + DIFFUSION_GIB + MARGIN_GIB
    if render is None and memory is None and normal in ("bf16", "fp16") and budget < threshold:
        return "int8-fp16" if tier.get("fp16") else "int8"
    return normal


def memory_plan(tier, lm_gib, dit_gib, budget, host_ok, render=None, memory=None):
    """(render, memory, notes) for one song.

    A render mode the request names is kept, and so is its memory mode,
    except that swapping without host room for the copies becomes resident.
    Otherwise the tier's choice is stepped down while the song's peak in
    GiB (`lm_gib` the language model in the music stage, `dit_gib` the DiT's
    weights, plus the working memory of the parts) would not fit `budget`:
    live resident becomes live swap; live swap without host room, or
    without card room, becomes staged. Staged keeps the DiT and the decoder
    on the card together when they fit, else swaps them."""
    resident = dit_gib + DECODER_GIB + max(DIFFUSION_GIB, DECODE_GIB) + MARGIN_GIB
    swapping = max(dit_gib + DIFFUSION_GIB, DECODER_GIB + DECODE_GIB) + MARGIN_GIB
    notes = []
    if render is not None:
        memory = memory or (tier["memory"] if render == "live" else ("swap" if resident > budget and host_ok else "resident"))
        if memory == "swap" and not host_ok:
            notes.append("no host room to swap the DiT and the decoder: resident")
            memory = "resident"
        return render, memory, notes
    render = tier["render"]
    memory = memory or tier["memory"]
    if render == "live":
        if memory == "resident" and lm_gib + resident > budget:
            notes.append(f"live resident needs {lm_gib + resident:.1f} of {budget:.1f} GB: swap")
            memory = "swap"
        if memory == "swap" and not host_ok:
            notes.append("no host room to swap the DiT and the decoder: staged")
            render = "staged"
        elif memory == "swap" and lm_gib + swapping > budget:
            notes.append(f"live swap needs {lm_gib + swapping:.1f} of {budget:.1f} GB: staged")
            render = "staged"
    if render != "live":
        memory = "swap" if resident > budget and host_ok else "resident"
    return render, memory, notes


class HardwareError(Exception):
    """This computer cannot write songs (no CUDA GPU, or too little memory)."""


class OutputError(Exception):
    """The song or its stream could not be written (`disk` when the disk is full)."""

    def __init__(self, e):
        super().__init__(str(e))
        self.full = disk_full(e)


def disk_full(e):
    import errno

    return isinstance(e, OSError) and (e.errno == errno.ENOSPC or getattr(e, "winerror", None) in (39, 112))


def pick_gpu(devices):
    """The GPU to write songs on among NVML's `devices`: the most memory,
    then the newest compute capability, then the first."""
    if not devices:
        return None
    return max(devices, key=lambda d: (d["total"], tuple(d["cc"]), -d["index"]))


def gpu_facts(devices=None):
    """The CUDA GPU the worker uses (cuda:0): {"name", "total", "free",
    "cc", "source"}, memory in bytes; None without a usable CUDA GPU.

    From NVML (`devices`, see `nvml_gpus`) when it answered: no model and
    no CUDA context is needed. With several NVIDIA GPUs and no
    CUDA_VISIBLE_DEVICES of the user's, the one `pick_gpu` chooses is made
    cuda:0 by its UUID before PyTorch starts CUDA. Without NVML, or when
    the user set CUDA_VISIBLE_DEVICES, PyTorch's device properties are read
    instead (that starts the CUDA driver, still without a model). Either
    way PyTorch must be able to use the GPU: an NVIDIA GPU whose driver is
    too old for this PyTorch counts as none."""
    chosen = None
    if devices and not os.environ.get("CUDA_VISIBLE_DEVICES", "").strip():
        chosen = pick_gpu(devices)
        if len(devices) > 1 and chosen.get("uuid", "").startswith("GPU-"):
            os.environ["CUDA_VISIBLE_DEVICES"] = chosen["uuid"]
            log(f"{len(devices)} NVIDIA GPUs: writing songs on {chosen['name']} ({chosen['uuid']})")
    try:
        if not torch.cuda.is_available():
            if devices:
                log("an NVIDIA GPU is present, but PyTorch cannot use it (is the driver older than CUDA 13 needs?)")
            return None
        if chosen is None:
            props = torch.cuda.get_device_properties(0)
            return {"name": props.name, "total": int(props.total_memory), "free": None, "cc": (int(props.major), int(props.minor)),
                    "source": "torch"}
        cc = tuple(chosen["cc"])
        if cc == (0, 0):  # an NVML too old to say
            props = torch.cuda.get_device_properties(0)
            cc = (int(props.major), int(props.minor))
    except Exception as e:  # a broken driver
        log(f"no CUDA GPU: {type(e).__name__}: {e}")
        return None
    return {"name": chosen["name"], "total": int(chosen["total"]), "free": int(chosen["free"]), "cc": cc, "source": "nvml"}


def env_number(name):
    value = os.environ.get(name, "").strip()
    if not value:
        return None
    try:
        number = float(value)
    except ValueError:
        log(f"{name}={value!r} is not a number: ignored")
        return None
    if not math.isfinite(number) or number <= 0:
        log(f"{name}={value!r} is not a positive number: ignored")
        return None
    return number


def choose_tier(facts, forced=None, pretend_gib=None):
    """The tier for this GPU: from its total memory (or
    `pretend_gib`, AMS_FLASH_VRAM_GB) and whether it computes in bf16
    (compute capability 8.0 and up); `forced` (AMS_FLASH_TIER) overrides the
    choice by memory. Returns the hello's "tier" object."""
    forced = (forced or "auto").strip().lower()
    if facts is None:
        return {"name": "cpu", "lm": "int4", "dit": "bf16", "render": "staged", "memory": "swap", "vram_gb": 0.0, "fp16": False,
                "can_write": True, "gpu": None, "cc": None, "free_gb": None,
                "reason": "CPU staged generation"}
    real = facts["total"] / 2**30
    vram = min(real, pretend_gib) if pretend_gib else real
    cc = tuple(facts["cc"])
    bf16 = cc >= (8, 0)
    free = facts.get("free")
    seen = {"gpu": facts["name"], "cc": f"{cc[0]}.{cc[1]}",
            "free_gb": round(min(free / 2**30, vram), 2) if free is not None else None}
    note = ""
    name = None
    if forced not in ("", "auto"):
        base = forced[:-5] if forced.endswith("-fp16") else forced
        if base == "cpu":
            return choose_tier(None)
        if base in TIERS:
            name = base
            bf16 = bf16 and not forced.endswith("-fp16")
            note = f"AMS_FLASH_TIER={forced}"
        else:
            note = f"AMS_FLASH_TIER={forced} is unknown, chosen by memory"
    if name is None:
        for tier, t in TIERS.items():
            if vram >= t["min_gib"]:
                name = tier
                break
    if pretend_gib:
        note = (note + "; " if note else "") + f"AMS_FLASH_VRAM_GB={pretend_gib:g}"
    gpu = f"{facts['name']}, {vram:.1f} GB, compute {cc[0]}.{cc[1]}"
    if name is None:
        return {"name": "small", "lm": None, "dit": None, "render": None, "memory": None, "vram_gb": round(vram, 2), "fp16": not bf16,
                "can_write": False, **seen, "reason": f"{gpu}: songs need a GPU with at least 4 GB" + (f" ({note})" if note else "")}
    t = TIERS[name]
    lm, dit = t["lm"], t["dit"]
    if not bf16:
        lm, dit = lm + "-fp16", ("fp16" if dit == "bf16" else dit + "-fp16")
    how = {"live": "windows rendered while the song is written", "staged": "windows rendered after the song is written"}[t["render"]]
    keep = {"resident": "all parts kept on the card", "swap": "the DiT and the decoder taking turns on the card"}[t["memory"]]
    reason = f"{gpu}: {name} tier, {lm} language model, {dit} DiT, {how}, {keep}" + (f" ({note})" if note else "")
    return {"name": name + ("" if bf16 else "-fp16"), "lm": lm, "dit": dit, "render": t["render"], "memory": t["memory"],
            "vram_gb": round(vram, 2), "fp16": not bf16, "can_write": True, **seen, "reason": reason}


# ---------------------------------------------------------------- host memory budget


def host_room():
    """Bytes of host memory the worker may still lock for weight copies:
    what is available (physical, and commit where the system reports it),
    less a reserve for the system and the app (the larger of 3 GiB and 15%
    of the memory). AMS_FLASH_HOST_GB caps the copies (0 turns them off)."""
    total, available, commit = host_memory()
    if not total:
        return 0
    room = min(available, commit) if commit else available
    return int(room - max(3 * 2**30, 0.15 * total))


class Part:
    """One model of the song and where its weights are: on the card, in a
    page-locked host copy (`copy`, with `tree` the weights in it), or not
    built yet. `key` says what was built (precision and the like); asking
    for another key drops this one first."""

    def __init__(self, name):
        self.name = name
        self.model = None
        self.key = None
        self.on_card = False
        self.copy = None
        self.tree = None
        self.ready = threading.Event()  # set when no read-ahead is building it
        self.ready.set()
        self.error = None

    def host_bytes(self):
        return self.copy.nbytes if self.copy is not None else 0


class ReadAhead:
    """Builds parts into page-locked host copies on a thread while the
    language model writes (the DiT file is read while the song is being
    planned), so that they reach the card in a fraction of a second when
    the song needs them. A part is read ahead only when the host has room
    for it; otherwise it is loaded from its file when needed, as before."""

    def __init__(self, composer, jobs, cancelled):
        self.c = composer
        self.jobs = jobs  # [(name, key, build(copy) -> model, bytes)]
        self.cancelled = cancelled
        self.stop = False
        self.done = []
        for name, key, build, size in jobs:
            self.c.part(name).ready.clear()
        self.thread = threading.Thread(target=self.run, name="read-ahead", daemon=True)
        self.thread.start()

    def run(self):
        for name, key, build, size in self.jobs:
            p = self.c.part(name)
            try:
                if self.stop or self.cancelled():
                    continue
                if self.c.host_left(name) < size:
                    log(f"read-ahead: no host room for {name} ({size / 2**30:.2f} GiB)")
                    continue
                clock = time.time()
                copy = HostCopy(expect=size, pin=self.c.device == "cuda")
                try:
                    model = build(copy, lambda: self.stop or self.cancelled())
                except BaseException:
                    copy.release()
                    raise
                with self.c.parts_lock:
                    p.model, p.key, p.copy, p.tree, p.on_card = model, key, copy, model.weights(), False
                self.done.append((name, round(time.time() - clock, 2)))
                log(f"read ahead {name}: {copy.nbytes / 2**30:.2f} GiB in {time.time() - clock:.1f} s"
                    f"{'' if copy.locked() else ' (not page-locked)'}")
            except Cancelled:
                pass
            except BaseException as e:  # the part is then built when needed, which reports the error
                p.error = e
                log(f"read-ahead of {name} failed: {type(e).__name__}: {e}")
            finally:
                p.ready.set()

    def close(self):
        self.stop = True
        self.thread.join()


class Renderer:
    """Turns music codes into audio, window by window (section 10), and
    publishes every sample as soon as it is final: appended to the stream
    file (raw float32 stereo) with a `pcm` event."""

    def __init__(self, composer, rid, seed, cancelled, pcm_path, whole=False, expect=0, started=None, live=False, limiter=None):
        self.c = composer
        self.live = live
        self.limiter = limiter
        self.published = 0
        self.rid = rid
        self.seed = seed
        self.cancelled = cancelled
        self.whole = whole
        self.timeline = Timeline()
        self.pieces = []
        self.seconds = {"diffusion": 0.0, "decode": 0.0}
        self.windows = 0
        self.evals = 0
        self.chunks = 0
        self.expect = expect
        self.first_audio = None  # seconds from the request to the first published sample
        self.started = started or time.time()
        self.path = pcm_path
        try:
            self.stream = open(pcm_path, "wb") if pcm_path else None
        except OSError as e:
            raise OutputError(e) from e

    def expected_windows(self, frames):
        planned = 1 if self.whole else len(window_plan(max(1, frames)))
        return max(planned, self.windows + 1)

    def ready(self, available, closed=False):
        if self.whole:
            return closed and self.windows == 0
        return self.timeline.next_window(available, closed) is not None

    def render(self, codes, closed=False):
        """Render every window the codes so far allow."""
        while self.ready(len(codes), closed):
            if self.whole:
                w = Window(0, len(codes), 0, 0, True)
            else:
                w = self.timeline.next_window(len(codes), closed)
            self.window(w, codes, closed)

    def window(self, w, codes, closed):
        total = self.expected_windows(len(codes) if closed else max(len(codes), self.expect))
        index = self.windows + 1

        def on_eval():
            self.evals += 1
            self.c.send({"id": self.rid, "stage": "diffusion", "step": self.evals, "of": 16 * total, "window": index, "windows": total})
            if self.cancelled():
                raise Cancelled()

        if self.live:
            self.c.stage_peak("music")  # what the language model used since the last window
        dit = self.c.use_dit(self.rid)
        self.c.stage_peak("swap")
        clock = time.time()
        if _VK is not None:
            _VK.active = any(_VK.fast)
            previous_calls = _VK.calls
            _, available, commit = host_memory()
            if available:
                # The adapter can be an integrated device using shared RAM.
                spare = max(0, min(available, commit or available) - (2 << 30))
                _VK.limit = min(_VK.limit, spare//2)
        try:
            latent = dit.generate(codes[w.start:w.end], self.timeline.reference(w), w.redo, self.seed, whole=self.whole, on_eval=on_eval)
        finally:
            if _VK is not None:
                log(f"Vulkan: {_VK.calls-previous_calls} products, {_VK.used//2**20} MiB in cache")
                _VK.clear()
        if self.c.device == "cuda":
            torch.cuda.synchronize()
        self.seconds["diffusion"] += time.time() - clock
        self.c.stage_peak("diffusion")
        # A local reference keeps the weights alive even if park() drops
        # the part because RAM is too low to make a host copy.
        del dit
        self.c.done_with_dit()
        decoder = self.c.use_decoder(self.rid)
        self.c.stage_peak("swap")
        clock = time.time()
        pcm_start = self.timeline.committed - w.start * SAMPLES_PER_FRAME
        self.timeline.begin(w, pcm_start)
        chunks = len(decoder.chunks(w.end - w.start, pcm_start))
        for n, piece in enumerate(decoder.pieces(latent, pcm_start, self.cancelled)):
            self.chunks += 1
            self.c.send({"id": self.rid, "stage": "decode", "step": n + 1, "of": chunks, "window": index, "windows": total})
            begin, out = self.timeline.feed(piece)
            if out.shape[0]:
                self.publish(out)
        self.timeline.end(latent.cpu())
        self.seconds["decode"] += time.time() - clock
        self.c.stage_peak("decode")
        del decoder
        self.c.done_with_decoder()
        self.windows += 1

    def publish(self, piece):
        """Final samples from the timeline, through the limiter (if any) to
        the stream and the song."""
        self.out(self.limiter.push(piece) if self.limiter is not None else piece)

    def out(self, piece):
        if not piece.shape[0]:
            return
        if self.first_audio is None:
            self.first_audio = time.time() - self.started
        self.pieces.append(piece)
        self.published += piece.shape[0]
        if self.stream:
            data = piece.float().contiguous()
            try:
                self.stream.write(ctypes.string_at(data.data_ptr(), data.numel() * 4))
                self.stream.flush()
            except OSError as e:
                raise OutputError(e) from e
            self.c.send({"id": self.rid, "pcm": {"file": self.path, "samples": int(self.published)}})

    def finish(self, codes):
        """The music is complete: render what is left and return the song."""
        self.render(codes, closed=True)
        begin, piece = self.timeline.finish()
        if piece.shape[0]:
            self.publish(piece)
        if self.limiter is not None:
            self.out(self.limiter.flush())
        audio = torch.cat(self.pieces) if self.pieces else torch.empty(0, 2)
        if audio.shape[0] != len(codes) * SAMPLES_PER_FRAME:
            raise RuntimeError(f"the song has {audio.shape[0]} samples, expected {len(codes) * SAMPLES_PER_FRAME}")
        return audio

    def close(self):
        if self.stream:
            try:
                self.stream.close()
            except OSError:
                pass
            self.stream = None


class Composer:
    """Holds the models between songs and writes one song at a time.

    Parts (the language model, the two text towers, the DiT, the decoder)
    are built from their files when a song first needs them. After use a
    part is parked: its weights move to a page-locked host copy, if the host
    has room (`host_room`), so the next use brings them back to the card in
    a fraction of a second; otherwise the part is dropped and read from its
    file again when needed. The tier (`choose_tier`)
    decides the precisions and how a song runs:

      live      each window is rendered as soon as its music tokens are
                written, the language model pausing meanwhile, so playback
                can start about half a minute in, whatever the song's length.
                memory resident: the DiT and the decoder stay on the card
                with the language model (12 GB and more).
                memory swap: the DiT and the decoder take turns on the card,
                each brought from its host copy for its part of a window
                (8 GB and 6 GB).
      staged    the language model writes the whole song and is parked,
                then the text towers encode the conditions one at a time,
                then the windows are rendered. Used where the host has no
                room for the copies that swapping needs, and below 6 GB.

    After a song every part leaves the card on cards below 12 GB; host
    copies stay for the next song while the worker lives (`unload` and the
    end of the worker free them). Every load checks free GPU memory first,
    so a full card is reported instead of spilling into shared memory."""

    def __init__(self, models, send, tier=None, facts=None):
        self.models = models
        self.send = send
        self.device = "cuda" if torch.cuda.is_available() else "cpu"
        if tier and tier.get("name") == "cpu":
            self.device = "cpu"
        if tier is None:
            facts = gpu_facts() if self.device == "cuda" else None
            tier = choose_tier(facts)
        self.facts = facts
        self.tier = tier
        self.song_dit = tier.get("dit")
        self.parts = {}
        self.parts_lock = threading.Lock()
        self.dit_st = None
        self.dit_tok = None
        self.texts = {}
        self.cond = None
        self.memory = None
        self.int4_ok = None
        self.peaks = {}
        self.loading = 0.0
        self.moves = []
        self.cap = None
        self.started = False
        self.loaded = False
        self.ahead_log = None
        self.host_limit = env_number("AMS_FLASH_HOST_GB")
        if os.environ.get("AMS_FLASH_HOST_GB", "").strip() == "0":
            self.host_limit = 0.0

    # ------------------------------------------------------------ the card

    def start(self):
        """First work of the worker: the CUDA context, the emulated card size
        (AMS_FLASH_VRAM_GB) and the precision of the tier."""
        if self.started:
            return
        self.started = True
        use_half(bool(self.tier.get("fp16")))
        if self.device != "cuda":
            torch.set_num_threads(max(1, min(8, (os.cpu_count() or 4) // 2)))
            return
        torch.backends.cuda.matmul.allow_tf32 = False
        torch.backends.cudnn.allow_tf32 = False
        pretend = env_number("AMS_FLASH_VRAM_GB")
        total = torch.cuda.get_device_properties(0).total_memory
        if pretend and pretend * 2**30 < total:
            self.cap = int((pretend - CONTEXT_GIB) * 2**30)
            torch.cuda.set_per_process_memory_fraction(max(0.05, self.cap / total))
            log(f"emulating a {pretend:g} GB card: PyTorch may use {self.cap / 2**30:.2f} GiB")

    def precisions(self):
        return [p for p, folder in PRECISIONS if os.path.isfile(os.path.join(self.models, folder, "model.safetensors"))]

    def total_gib(self):
        if self.device != "cuda":
            return 0.0
        if self.cap is not None:
            return (self.cap / 2**30) + CONTEXT_GIB
        return torch.cuda.get_device_properties(0).total_memory / 2**30

    def default_precision(self):
        """The tier's language model where it is installed, else what is,
        INT4 first on GPUs with the int4 kernel, BF16 first elsewhere. Only
        one precision is ever loaded."""
        installed = self.precisions()
        if not installed:
            raise FileNotFoundError("no language model folder (lm, lm-fp8 or lm-int4) with model.safetensors")
        want = (self.tier.get("lm") or "int4").split("-")[0]
        if want in installed:
            return want
        order = ("int4", "bf16", "fp8") if self.int4_works() else ("bf16", "int4", "fp8")
        for p in order:
            if p in installed:
                return p

    def int4_works(self):
        if self.int4_ok is None:
            self.int4_ok = self.device == "cuda" and ACT is torch.bfloat16 and int4_kernel_works(self.device)
        return self.int4_ok

    def info(self):
        out = {"torch": torch.__version__, "device": self.device, "precisions": self.precisions(), "tier": self.tier}
        if _VK is not None and any(_VK.fast):
            out.update(device="vulkan", gpu=_VK.name)
        if self.device == "cuda" and self.facts is not None:
            # From the detection at hello: asking PyTorch would start CUDA.
            out["gpu"] = self.facts["name"]
            out["vram_gb"] = round(self.facts["total"] / 2**30, 1)
        return out

    def empty(self):
        if self.device == "cuda":
            import gc

            gc.collect()
            torch.cuda.empty_cache()

    def free(self, *names):
        """Drop parts (weights and host copies) and give the card memory back."""
        for name in names:
            self.drop(name)
        self.empty()

    def free_gib(self):
        """GPU memory PyTorch can still get, within the emulated card size."""
        if self.device != "cuda":
            return 0.0
        free, total = torch.cuda.mem_get_info()
        cached = torch.cuda.memory_reserved() - torch.cuda.memory_allocated()
        room = free + cached
        if self.cap is not None:
            room = min(room, self.cap - torch.cuda.memory_allocated())
        return room / 2**30

    def need(self, gib, what):
        """Refuse to load `what` when less than `gib` GiB of GPU memory is free."""
        if self.device != "cuda":
            return
        if self.free_gib() < gib:
            self.empty()
        free = self.free_gib()
        if free < gib:
            raise torch.cuda.OutOfMemoryError(
                f"{what} needs about {gib:.1f} GB of free GPU memory, {free:.1f} GB of {self.total_gib():.1f} GB are free")

    def stage_peak(self, name):
        """Note the peak GPU memory since the last note under `name` (the
        allocator's peak and what it had reserved from the card, in GiB)."""
        if self.device != "cuda":
            return
        alloc = torch.cuda.max_memory_allocated() / 2**30
        reserved = torch.cuda.max_memory_reserved() / 2**30
        old = self.peaks.get(name, [0.0, 0.0])
        self.peaks[name] = [round(max(old[0], alloc), 2), round(max(old[1], reserved), 2)]
        torch.cuda.reset_peak_memory_stats()

    # ------------------------------------------------------------ parts

    def part(self, name):
        with self.parts_lock:
            if name not in self.parts:
                self.parts[name] = Part(name)
            return self.parts[name]

    def on_card(self, name):
        p = self.parts.get(name)
        return p.model if p is not None and p.on_card else None

    @property
    def lm(self):
        return self.on_card("lm")

    @property
    def dit(self):
        return self.on_card("dit")

    @property
    def decoder(self):
        return self.on_card("decoder")

    def host_bytes(self):
        with self.parts_lock:  # the read-ahead thread asks too
            parts = list(self.parts.values())
        return sum(p.host_bytes() for p in parts)

    def host_left(self, name=None):
        """Bytes that more host copies may take. While the DiT and the
        decoder take turns on the card (memory swap), room for their copies
        is kept back from other parts' copies (`name`)."""
        room = host_room()
        if self.host_limit is not None:
            room = min(room, int(self.host_limit * 2**30) - self.host_bytes())
        if self.memory == "swap" and name not in ("dit", "decoder"):
            for other, size in (("dit", DIT_GIB[self.dit_quant()]), ("decoder", DECODER_GIB)):
                p = self.parts.get(other)
                if p is None or p.copy is None:
                    room -= int(size * 2**30)
        return room

    def bring(self, rid, name, key, build, gib, keep=(), what=None):
        """Part `name` on the card: as it is, from its host copy, or built
        from its file by `build()`. Parts not in `keep` leave the card first
        when there is no room."""
        p = self.part(name)
        p.ready.wait()
        if p.model is not None and p.key != key:
            self.drop(name)
        if p.on_card:
            return p.model
        clock = time.time()
        if p.tree is not None:
            self.make_room(gib + MARGIN_GIB, keep + (name,), what or name)
            p.model.set_weights(p.copy.upload(p.tree, self.device))
            if self.device == "cuda":
                torch.cuda.current_stream().synchronize()
            how = "host"
        else:
            if p.error is not None:
                log(f"loading {name} from its file after the read-ahead failed")
                p.error = None
            self.make_room(gib + MARGIN_GIB, keep + (name,), what or name)
            if what:
                self.send({"id": rid, "stage": "load", "what": what, "step": {"lm": 0, "dit": 1, "decoder": 2}.get(what, 0), "of": 3})
            model = build()
            with self.parts_lock:
                p.model, p.key = model, key
            how = "file"
        p.on_card = True
        p.key = key
        seconds = time.time() - clock
        self.loading += seconds
        self.moves.append([name, how, round(seconds, 3)])
        return p.model

    def make_room(self, gib, keep, what):
        if self.device != "cuda":
            return
        if self.free_gib() < gib:
            for other in ("decoder", "prompt", "lyric", "dit", "lm"):
                if other not in keep and self.on_card(other) is not None:
                    self.park(other)
                    self.empty()
                    if self.free_gib() >= gib:
                        break
        self.need(gib, {"lm": "the language model", "dit": "the DiT", "decoder": "the audio decoder"}.get(what, "a text encoder"))

    def park(self, name):
        """Part `name` off the card: into its host copy (made now if the host
        has room), else dropped. The caller empties the cache when the
        memory must go back to the card."""
        p = self.parts.get(name)
        if p is None or not p.on_card:
            return
        # A staged host tier already owns CPU tensors. Do not retain a
        # second host copy. GPU tiers may use CPU tensors in simulation.
        if self.tier["name"] in ("cpu", "vulkan"):
            self.drop(name)
            return
        if p.tree is None:
            weights = p.model.weights()
            size = tree_bytes(weights)
            if self.host_left(name) < size:
                self.drop(name)
                return
            copy = HostCopy(expect=size, pin=self.device == "cuda")
            try:
                p.tree = map_tree(weights, copy.place)
                p.copy = copy
            except Exception as e:  # no host memory after all
                copy.release()
                log(f"no host copy of {name}: {type(e).__name__}: {e}")
                self.drop(name)
                return
        p.model.set_weights(p.tree)
        p.on_card = False

    def drop(self, name):
        p = self.parts.get(name)
        if p is None:
            return
        p.ready.wait()
        with self.parts_lock:
            if p.copy is not None:
                p.copy.release()
            p.model, p.key, p.copy, p.tree, p.on_card = None, None, None, None, False

    def unload(self):
        """Everything off the card and out of host memory."""
        for name in list(self.parts):
            self.drop(name)
        self.parts = {}
        self.texts = {}
        if self.dit_st is not None:
            self.dit_st.close()
            self.dit_st = None
        self.empty()

    def keep_host(self):
        """Drop host copies while the host has less room than its reserve,
        the least useful first (the towers, then the language model)."""
        for name in ("prompt", "lyric", "lm", "decoder", "dit"):
            if self.host_left() >= 0:
                return
            p = self.parts.get(name)
            if p is not None and p.copy is not None and not p.on_card:
                log(f"host memory is short: dropping the host copy of {name}")
                self.drop(name)

    # ------------------------------------------------------------ the models

    def lm_key(self, precision, depth):
        return (precision, depth, ACT)

    def load_lm(self, rid, precision, depth, cancelled=None):
        folder = dict(PRECISIONS)[precision]
        gib = (0.95 if precision == "int4" and self.int4_works() else 2.7 if ACT is torch.bfloat16 else 3.7) + 1.3  # weights, text rows, caches

        def build():
            clock = time.time()
            lm = LoopLM(os.path.join(self.models, folder), precision, self.device, depth, cancelled)
            log(f"loaded the {precision} language model (loop depth {lm.depth}, int4 kernel {lm.kernel}) "
                f"in {time.time() - clock:.1f} s, {lm.weight_bytes() / 2**30:.2f} GiB on {self.device}")
            return lm

        lm = self.bring(rid, "lm", self.lm_key(precision, depth), build, gib, what="lm")
        return lm

    def dit_file(self):
        if self.dit_st is None:
            self.dit_st = SafeTensors(os.path.join(self.models, "dit", "weights.safetensors"))
            self.dit_tok = load_dit_tokenizer(os.path.join(self.models, "dit", "tokenizer"))
        return self.dit_st

    def dit_quant(self):
        return (self.song_dit or "bf16").split("-")[0].replace("fp16", "bf16")

    def dit_key(self):
        return ("dit", self.dit_quant(), ACT)

    def build_dit(self, place=None, cancelled=None):
        st = self.dit_file()
        dit = FlashDiT(os.path.join(self.models, "dit"), self.device, st, place=place, quant=self.dit_quant(), cancelled=cancelled)
        st.require_all_used(skip=("prompt_encoder.", "lyrics_encoder."))
        return dit

    def build_tower(self, name, place=None, cancelled=None):
        prefix = {"prompt": "prompt_encoder", "lyric": "lyrics_encoder"}[name]
        return TextTower(self.dit_file(), prefix, self.device, place=place, cancelled=cancelled)

    def build_decoder(self, place=None, cancelled=None):
        return SpectralDecoder(os.path.join(self.models, "decoder"), self.device, place=place, cancelled=cancelled)

    def read_ahead(self, mode, cancelled, texts):
        """Start reading the parts this song will need into host copies, in
        the order it needs them, while the language model writes. Only
        parts that are not already on the card or in a copy, and only while
        the host has room."""
        jobs = []
        sizes = {"prompt": 0.93, "lyric": 0.93, "dit": DIT_GIB[self.dit_quant()] - 0.05, "decoder": 0.34}
        want = [n for n in ("prompt", "lyric") if texts.get(n) is None] + ["dit", "decoder"]
        for name in want:
            p = self.part(name)
            key = self.dit_key() if name == "dit" else (name, ACT)
            if p.model is not None and p.key == key:
                continue
            if p.model is not None:
                self.drop(name)
            if name == "dit":
                build = lambda copy, stop: self.build_dit(copy, stop)
            elif name == "decoder":
                build = lambda copy, stop: self.build_decoder(copy, stop)
            else:
                build = lambda copy, stop, n=name: self.build_tower(n, copy, stop)
            jobs.append((name, key, build, int(sizes[name] * 2**30)))
        if not jobs or self.device != "cuda" or self.host_limit == 0.0:
            return None
        self.dit_file()  # opened here, not on the thread
        return ReadAhead(self, jobs, cancelled)

    def encode_texts(self, rid, prompt, lyric, cancelled):
        """Both condition texts through their towers, one tower at a time,
        each leaving the card as soon as it has encoded its text."""
        st = self.dit_file()
        out = []
        for n, (name, text, limit) in enumerate((("prompt", prompt, 512), ("lyric", lyric, 2048))):
            if text in self.texts.get(name, {}):
                out.append(self.texts[name][text].to(self.device))
                continue
            if cancelled():
                raise Cancelled()
            self.send({"id": rid, "stage": "text", "step": n, "of": 2})
            tower = self.bring(rid, name, (name, ACT), lambda n=name: self.build_tower(n, cancelled=cancelled), TOWER_GIB, keep=("lm",))
            ids = self.dit_tok.encode(text, add_special_tokens=False).ids[:limit]
            encoded = tower.encode(ids)
            if not bool(torch.isfinite(encoded).all()):
                raise RuntimeError(f"the {name} encoder produced non-finite values")
            del tower
            self.texts[name] = {text: encoded.cpu()}
            out.append(encoded)
            self.park(name)
            self.empty()
        self.send({"id": rid, "stage": "text", "step": 2, "of": 2})
        return out

    def use_dit(self, rid):
        """The DiT on the card, with this song's condition."""
        dit = self.dit
        if dit is None:
            keep = ("lm", "decoder") if self.memory == "resident" else ("lm",)
            dit = self.bring(rid, "dit", self.dit_key(), lambda: self.build_dit(), DIT_GIB[self.dit_quant()] + DIFFUSION_GIB, keep=keep, what="dit")
            dit.set_condition(*self.cond)
        elif dit.cond is None:
            dit.set_condition(*self.cond)
        return dit

    def done_with_dit(self):
        # Re-evaluate the *actual* headroom after diffusion. A different
        # process may have claimed RAM/VRAM since the initial plan.
        if self.device != "cuda":
            self.drop("dit")
            return
        need = DECODE_GIB + MARGIN_GIB + (DECODER_GIB if self.decoder is None else 0.0)
        room = self.free_gib()
        if self.memory == "resident" and room >= need:
            return
        p = self.parts.get("dit")
        if p is None or not p.on_card:
            return
        if p.copy is None and self.host_left("dit") < tree_bytes(p.model.weights()):
            if room >= need:
                log("no host room for the DiT: both parts still fit on the card")
                self.memory = "resident"
                return
            # A reload next window costs time, but the decoder can run now.
            log(f"no host room for the DiT and only {room:.2f} GiB free: release it before decoding")
        self.memory = "swap"
        self.park("dit")
        self.empty()

    def use_decoder(self, rid):
        decoder = self.decoder
        if decoder is None:
            keep = ("lm", "dit") if self.memory == "resident" else ("lm",)
            decoder = self.bring(rid, "decoder", ("decoder", ACT), lambda: self.build_decoder(), DECODER_GIB + DECODE_GIB, keep=keep, what="decoder")
            if not self.loaded:
                self.loaded = True
                self.send({"id": rid, "stage": "load", "what": "done", "step": 3, "of": 3})
        return decoder

    def done_with_decoder(self):
        if self.memory == "swap":
            self.park("decoder")
            self.empty()

    def load(self, rid):
        """Load the language model, the first stage of every song (only
        when the app asks for it; nothing loads when the worker starts)."""
        if not self.tier["can_write"]:
            raise HardwareError(self.tier["reason"])
        self.start()
        with torch.inference_mode():
            self.load_lm(rid, self.default_precision(), None)
        self.send({"id": rid, "stage": "load", "what": "done", "step": 3, "of": 3})

    def plan_memory(self, precision, render, memory):
        """How this song uses the card: (render, memory, note), by
        `memory_plan` from the tier, the sizes of this song's parts, the
        card memory it may use and whether the host has room for the copies
        that swapping needs."""
        if self.device != "cuda":
            return "staged", "swap", None
        lm = LM_MUSIC_GIB["int4" if precision == "int4" and self.int4_works() else "other"]
        # The card as planned (its size less the context and the desktop's
        # share), but never more than is free now: other programs may hold
        # more than the desktop's share (a game, a second AI program).
        planned = self.total_gib() - CONTEXT_GIB - DESKTOP_GIB
        now = self.free_gib() + torch.cuda.memory_allocated() / 2**30
        budget = min(planned, now)
        selected = song_dit(self.tier, budget, render, memory)
        if selected != self.song_dit:
            # Do not reuse the previous song's weights or host copy at a
            # different precision. The previous read-ahead has joined.
            self.drop("dit")
            self.empty()
            self.song_dit = selected
        dit = DIT_GIB[self.dit_quant()]
        missing = 0
        for name, size in (("dit", dit), ("decoder", DECODER_GIB)):
            p = self.parts.get(name)
            if p is None or p.copy is None:
                missing += int(size * 2**30)
        host_ok = self.host_limit != 0.0 and (not missing or self.host_left("dit") >= missing)
        render, memory, notes = memory_plan(self.tier, lm, dit, budget, host_ok, render, memory)
        if selected != self.tier.get("dit"):
            notes.insert(0, f"{budget:.2f} GiB available: {selected} DiT for this song")
        if now < planned and notes:
            notes.insert(0, f"other programs hold {planned - now:.1f} GB more of the card than planned")
        return render, memory, "; ".join(notes) or None

    def generate(self, rid, spec, out, cancelled):
        if not self.tier["can_write"]:
            raise HardwareError(self.tier["reason"])
        self.start()
        o = options_from(spec, self.precisions())
        precision = o["precision"] or self.default_precision()
        timing = {}
        started = time.time()
        self.peaks = {}
        self.loading = 0.0
        self.moves = []
        self.cond = None
        self.loaded = False
        self.ahead_log = None
        if self.device == "cuda":
            torch.cuda.reset_peak_memory_stats()
        pcm_path = out + ".pcm" if o["stream"] else None
        renderer = None
        ahead = None
        self.keep_host()
        mode, memory, fallback = self.plan_memory(precision, o["render"], o["memory"])
        if fallback:
            log(fallback)
        self.memory = memory
        limiter = Limiter(o["ceiling_db"]) if o["limiter"] else None
        try:
            with torch.inference_mode():
                lm = self.load_lm(rid, precision, o["loop_depth"], cancelled)
                self.stage_peak("load")
                ahead = self.read_ahead(mode, cancelled, {})
                depth = lm.depth
                lm_kernel = bool(lm.kernel)
                writer = SongWriter(lm, lambda m: self.send({"id": rid, **m}), cancelled)
                song = writer.plan(o)
                self.stage_peak("plan")
                prompt_text, lyric_text, language = condition_texts(song["condition"], o["language"])
                lm.text_rows(False)
                self.empty()
                if mode == "live":
                    clock = time.time()
                    self.cond = self.encode_texts(rid, prompt_text, lyric_text, cancelled)
                    timing["text"] = round(time.time() - clock, 2)
                    self.stage_peak("text")
                    writer.score(song)
                    self.stage_peak("score")
                    lm.text_rows(False)
                    self.empty()
                    if memory == "resident":
                        self.use_dit(rid)
                        self.use_decoder(rid)
                    expect = song["music_limit"] if o["duration"] else round(song["duration"] * FRAME_RATE)
                    renderer = Renderer(self, rid, song["seed"], cancelled, pcm_path, expect=expect, started=started, live=True, limiter=limiter)
                    writer.music(song, on_code=lambda codes: renderer.render(codes) if renderer.ready(len(codes)) else None)
                    self.stage_peak("music")
                    audio = renderer.finish(song["codes"])
                else:
                    writer.score(song)
                    self.stage_peak("score")
                    writer.music(song)
                    self.stage_peak("music")
                    del writer, lm
                    self.park("lm")
                    self.empty()
                    if cancelled():
                        raise Cancelled()
                    clock = time.time()
                    self.cond = self.encode_texts(rid, prompt_text, lyric_text, cancelled)
                    timing["text"] = round(time.time() - clock, 2)
                    self.stage_peak("text")
                    renderer = Renderer(self, rid, song["seed"], cancelled, pcm_path, whole=mode == "whole", expect=len(song["codes"]), started=started,
                                        limiter=limiter)
                    audio = renderer.finish(song["codes"])
                timing.update(song["timing"])
                timing["diffusion"] = round(renderer.seconds["diffusion"], 2)
                timing["decode"] = round(renderer.seconds["decode"], 2)
                timing["load"] = round(self.loading, 2)
                renderer.close()
        except BaseException as e:
            if ahead is not None:
                ahead.close()
                ahead = None
            if renderer is not None:
                renderer.close()
            for path in (out + ".part", pcm_path):
                if path and os.path.exists(path):
                    try:
                        os.remove(path)
                    except OSError:
                        pass
            self.cond = None
            if self.lm is not None:
                self.lm.release()
            if not gpu_broken(e):
                if isinstance(e, torch.cuda.OutOfMemoryError) or self.tier.get("memory") != "resident":
                    self.leave_card()
            raise
        finally:
            if ahead is not None:
                ahead.close()
                self.ahead_log = ahead.done
        self.cond = None
        if self.tier.get("memory") != "resident" or memory != "resident" or self.memory != "resident":
            # Below 12 GB nothing stays on the card between songs; the host
            # copies bring the parts back in about a second.
            self.leave_card()
        gain_db = 0.0
        if limiter is None:
            # For `limiter: false`: the file must not
            # clip; the stream has already gone out as is.
            peak = float(audio.abs().max()) if audio.numel() else 0.0
            if peak > 1.0:
                audio = audio / peak
                gain_db = -20 * math.log10(peak)
        try:
            write_wav(out, audio)
        except OSError as e:
            for path in (out + ".part", pcm_path):
                if path and os.path.exists(path):
                    try:
                        os.remove(path)
                    except OSError:
                        pass
            raise OutputError(e) from e
        peak_gb = max([v[0] for v in self.peaks.values()] + [0.0])
        timing["total"] = round(time.time() - started, 2)
        timing["first_audio"] = round(renderer.first_audio, 2) if renderer.first_audio is not None else None
        ram = process_memory()
        return {
            "file": out, "seed": song["seed"], "secs": audio.shape[0] / SAMPLE_RATE, "timing": timing,
            "peak_vram_gb": peak_gb, "language": language, "plan": song["meta"], "plan_text": song["plan"],
            "score": song["score"], "frames": len(song["codes"]), "ended": song["ended"], "precision": precision,
            "int4_kernel": lm_kernel, "loop_depth": depth, "lm_tokens_per_second": song["lm_tokens_per_second"],
            "render": mode, "windows": renderer.windows, "plan_attempts": song["plan_attempts"], "gain_db": round(gain_db, 2),
            "peaks_gib": self.peaks, "vram_gib": round(self.total_gib(), 2),
            "limiter": limiter.report() if limiter is not None else None,
            "tier": self.tier["name"], "memory": self.memory, "fallback": fallback, "dit": self.song_dit,
            "moves": self.moves, "read_ahead": self.ahead_log,
            "host_gib": round(self.host_bytes() / 2**30, 2),
            "ram_gib": round(ram.get("peak_working_set", 0) / 2**30, 2) if ram else None,
        }

    def leave_card(self):
        """Every part off the card (into host copies where there is room)."""
        for name in ("decoder", "prompt", "lyric", "dit", "lm"):
            if self.on_card(name) is not None:
                self.park(name)
        self.empty()


def gpu_broken(e):
    """Whether `e` left the CUDA context unusable (a sticky error: every
    later CUDA call fails), so the worker must end and be started anew.
    An out-of-memory from PyTorch's allocator is not: the worker frees
    memory and goes on."""
    if torch is None or not torch.cuda.is_available() or isinstance(e, torch.cuda.OutOfMemoryError):
        return False
    text = f"{type(e).__name__}: {e}"
    if "CUDA" not in text and "cuda" not in text and "Accelerator" not in text:
        return False
    try:
        x = torch.ones(16, device="cuda")
        torch.cuda.synchronize()
        return float(x.sum()) != 16.0
    except Exception:
        return True


# ---------------------------------------------------------------- takes (retake from a point)
#
# [ours] Upstream's retake (section 10.4): the music tokens up to an
# even frame `cut` are kept, the music stage goes on from there with a new
# seed, the DiT latents [:cut] and the audio up to the cut are kept, and the
# first new window redoes nothing. What a later retake needs is saved beside
# a song as `<song>.take` when its request asks for it ("keep": true).
#
# What Flash can and cannot do here: the plan (length, tempo, key, metre),
# the score and the description and lyrics the music was written under are
# all in the language model's prefix, before the first music token, so a
# retake keeps them. The lyrics after the point cannot change, and a song
# cannot be extended past the length its plan set (a changed prefix would
# no longer be the one the kept music was written under; upstream offers
# neither).
#
# This section only wraps Composer.generate: `taking` hands it a SongWriter
# and a Renderer that know about takes, so the song-writing code itself is
# the same for songs and retakes.

TAKE_VERSION = 1
# The old audio after the cut fades into the new take over this many frames
# (0.64 s, the length a window redoes). [ours] Upstream fades over 256 frames
# (10.24 s), which suits two renders of the same music; a retake's new music
# differs from the old after the cut, so the change starts where it was
# asked for. The latents before the cut are locked, so the join is smooth.
RETAKE_FADE = REDO


def take_file(out):
    """Where the take of the song written to `out` is kept."""
    return os.path.splitext(out)[0] + ".take"


def retake_cut(at, frames):
    """The frame a retake of a song of `frames` frames starts at for `at`
    seconds: rounded down to an even frame (80 ms), at least two frames in
    and two before the end."""
    at = float(at)
    if not math.isfinite(at):
        raise ValueError("the retake point is not a number")
    cut = int(math.floor(at * FRAME_RATE + 1e-9)) // 2 * 2
    if not 2 <= cut <= frames - 2:
        raise ValueError(f"the retake point must be between 0.08 s and {max(0, frames - 2) / FRAME_RATE:.2f} s")
    return cut


def read_wav(path):
    """A WAV written by `write_wav` (32-bit float, 48 kHz) as [samples, channels]."""
    with open(path, "rb") as f:
        raw = f.read()
    if raw[:4] != b"RIFF" or raw[8:12] != b"WAVE":
        raise ValueError(f"not a WAV file: {path}")
    pos, fmt = 12, None
    while pos + 8 <= len(raw):
        tag, size = raw[pos:pos + 4], struct.unpack("<I", raw[pos + 4:pos + 8])[0]
        body = raw[pos + 8:pos + 8 + size]
        if tag == b"fmt ":
            fmt = struct.unpack("<HHIIHH", body[:16])
        elif tag == b"data":
            if fmt is None or fmt[0] != 3 or fmt[5] != 32 or fmt[2] != SAMPLE_RATE:
                raise ValueError(f"not a 32-bit float {SAMPLE_RATE} Hz WAV: {path}")
            channels = fmt[1]
            usable = len(body) // (4 * channels) * 4 * channels
            return torch.frombuffer(bytearray(body[:usable]), dtype=torch.float32).reshape(-1, channels).clone()
        pos += 8 + size + (size & 1)
    raise ValueError(f"no sound in {path}")


def keep_take(out, song, renderer, gain_db):
    """Save what a retake of the song at `out` needs: its music tokens, the
    DiT latents, the language model's prefix (prompt, plan and score), the
    plan and the DiT conditions. Written through a .part file."""
    codes = list(song["codes"])
    latent = renderer.timeline.latent
    if latent.shape[0] != len(codes):
        raise RuntimeError(f"{latent.shape[0]} latent rows for {len(codes)} music tokens")
    data = {
        "version": TAKE_VERSION,
        "codes": torch.tensor(codes, dtype=torch.int32),
        "latent": latent.detach().float().cpu().contiguous(),
        "prefix": torch.tensor(list(song["prefix"]), dtype=torch.int64),
        "plan": str(song["plan"]),
        "meta": json.dumps(song["meta"], ensure_ascii=False, default=str),
        "condition": json.dumps(song["condition"], ensure_ascii=False, default=str),
        "score": song["score"] or "",
        "duration": float(song["duration"]),
        "music_limit": int(song["music_limit"]),
        "seed": int(song["seed"]),
        "gain_db": float(gain_db or 0.0),
        "samples": len(codes) * SAMPLES_PER_FRAME,
    }
    path = take_file(out)
    part = path + ".part"
    try:
        torch.save(data, part)
        os.replace(part, path)
    except BaseException:
        if os.path.exists(part):
            os.remove(part)
        raise
    return path


def read_take(path):
    """A take saved by `keep_take`, checked."""
    try:
        data = torch.load(path, map_location="cpu", weights_only=True)
    except FileNotFoundError as e:
        raise ValueError("the song's retake data is missing") from e
    except Exception as e:
        raise ValueError(f"the song's retake data cannot be read: {e}") from e
    if not isinstance(data, dict) or data.get("version") != TAKE_VERSION:
        raise ValueError("the song's retake data is from another version")
    try:
        codes = [int(c) for c in data["codes"].tolist()]
        latent = data["latent"].float()
        take = {
            "codes": codes, "latent": latent, "prefix": [int(t) for t in data["prefix"].tolist()], "plan": str(data["plan"]),
            "meta": json.loads(data["meta"]), "condition": json.loads(data["condition"]), "score": data["score"] or None,
            "duration": float(data["duration"]), "music_limit": int(data["music_limit"]), "seed": int(data["seed"]),
            "gain_db": float(data["gain_db"]), "samples": int(data["samples"]),
        }
    except (KeyError, TypeError, ValueError, AttributeError) as e:
        raise ValueError(f"the song's retake data is damaged: {e}") from e
    if (not 2 <= take["music_limit"] <= MAX_DURATION * FRAME_RATE or len(codes) > MAX_DURATION * FRAME_RATE
            or not 0 < take["duration"] <= MAX_DURATION or not -120 <= take["gain_db"] <= 0
            or not 0 < len(take["prefix"]) <= 32768 or not all(0 <= token <= MUSIC_LAST for token in take["prefix"])
            or not isinstance(take["meta"], dict) or not isinstance(take["condition"], dict)):
        raise ValueError("the song's retake data has invalid settings")
    if tuple(latent.shape) != (len(codes), 128) or take["samples"] != len(codes) * SAMPLES_PER_FRAME or not codes:
        raise ValueError("the song's retake data is damaged")
    if not all(0 <= c <= MUSIC_LAST - MUSIC_FIRST for c in codes) or not bool(torch.isfinite(latent).all()):
        raise ValueError("the song's retake data is damaged")
    return take


class RetakeTimeline(Timeline):
    """The timeline of a retake, seeded with what is kept: the latents and
    the audio up to the cut, and the old audio just after it, which fades
    into the first new window. That window redoes nothing (section 10.4).
    If the model ends the song right at the cut, the old audio after it is
    not the song's and is dropped."""

    fresh = True

    def next_window(self, available, closed):
        w = super().next_window(available, closed)
        if w is not None and self.fresh:
            w.redo = 0
        return w

    def end(self, latent):
        super().end(latent)
        self.fresh = False

    def finish(self):
        if self.fresh:
            self.pending = self.pending[:0]
        return super().finish()


class TakeWriter(SongWriter):
    """A SongWriter that remembers the song it wrote (for `keep_take`) and,
    given a take to continue (`source`), uses that song's plan, score and
    prefix instead of writing new ones and continues its music from the cut
    with the request's (new) seed."""

    source = None
    kept = None

    def plan(self, o):
        t = TakeWriter.source
        if t is None:
            return super().plan(o)
        meta = t["meta"]
        self.emit({"plan": {k: meta.get(k) for k in PLAN_FIELDS if k in meta}, "attempts": 0})
        return {"seed": int(o["seed"]), "user": "", "chat": "", "abc": bool(t["score"]), "plan": t["plan"], "meta": meta,
                "condition": t["condition"], "duration": t["duration"], "music_limit": t["music_limit"], "score": t["score"],
                "timing": {"plan": 0.0}, "plan_attempts": 0}

    def score(self, song):
        t = TakeWriter.source
        if t is None:
            return super().score(song)
        song["prefix"] = list(t["prefix"])
        song["score"] = t["score"]
        song["timing"]["score"] = 0.0

    def sample(self, stage, prefix, ids, seed, limit, on_token=None):
        t = TakeWriter.source
        if stage != "music" or t is None or ids:
            return super().sample(stage, prefix, ids, seed, limit, on_token)
        kept = [MUSIC_FIRST + c for c in t["codes"][: t["cut"]]]
        if on_token is not None:
            for n, token in enumerate(kept):
                on_token(token, n + 1)
        work = list(kept)
        shift = len(kept)
        reason, stop = super().sample(stage, prefix, work, seed, limit, None if on_token is None else lambda token, n: on_token(token, n + shift))
        ids.extend(work)
        return reason, stop

    def music(self, song, on_code=None):
        out = super().music(song, on_code)
        TakeWriter.kept = song
        return out


class TakeRenderer(Renderer):
    """A Renderer that remembers itself (for the latents `keep_take` saves)
    and, given a take (`source`), starts at its cut: the timeline holds the
    kept latents, and the kept audio is published at once, so the retake
    can be heard from the start while the rest is written."""

    source = None
    kept = None

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        TakeRenderer.kept = self
        t = TakeRenderer.source
        if t is None:
            return
        self.whole = False  # a retake goes on window by window from the cut
        timeline = RetakeTimeline()
        timeline.latent = t["latent"][: t["cut"]].clone()
        timeline.committed = t["cut"] * SAMPLES_PER_FRAME
        timeline.pending = t["after"]
        self.timeline = timeline
        # Do not let limiter lookahead attenuate the end of the already
        # mastered prefix in response to a peak AFTER the cut.
        before = t["before"]
        if (self.limiter is not None and not t["gain_db"] and before.numel()
                and float(before.abs().max()) <= self.limiter.ceiling + 1e-6):
            self.out(before)
        else:
            self.publish(before)


class taking:
    """While in effect, Composer.generate writes through TakeWriter and
    TakeRenderer; `source` is a take to continue, or None for a new song."""

    def __init__(self, source=None):
        self.source = source

    def __enter__(self):
        g = globals()
        self.saved = g["SongWriter"], g["Renderer"]
        TakeWriter.source = TakeRenderer.source = self.source
        TakeWriter.kept = TakeRenderer.kept = None
        g["SongWriter"], g["Renderer"] = TakeWriter, TakeRenderer
        return self

    def __exit__(self, *exc):
        g = globals()
        g["SongWriter"], g["Renderer"] = self.saved
        TakeWriter.source = TakeRenderer.source = None
        TakeWriter.kept = TakeRenderer.kept = None
        return False


def kept_take(result, out):
    """Save the take of the song just written, if it can be; a song whose
    take cannot be saved (a full disk) is still a song, only not one that
    can be retaken."""
    song, renderer = TakeWriter.kept, TakeRenderer.kept
    TakeWriter.kept = TakeRenderer.kept = None
    if song is None or renderer is None:
        return result
    try:
        result["take"] = keep_take(out, song, renderer, result.get("gain_db", 0.0))
    except Exception as e:
        log(f"the song cannot be retaken later: {type(e).__name__}: {e}")
    return result


def retake(composer, rid, msg, cancelled):
    """op retake: {"out", "spec" (the song's request, with a new seed or
    none for a random one), "take": {"from": the song's WAV, "state": its
    .take (default beside it), "at": seconds}}. The answer is a song like
    generate's, plus "retake": {"from", "at" (the point used), "frame"}."""
    take = msg.get("take") or {}
    source = str(take.get("from") or "")
    out = str(msg.get("out") or "")
    if not source or not out:
        raise ValueError("a retake needs the song (take.from) and an output file")
    if os.path.abspath(source) == os.path.abspath(out):
        raise ValueError("a retake cannot overwrite the song it comes from")
    t = read_take(str(take.get("state") or take_file(source)))
    try:
        audio = read_wav(source)
    except FileNotFoundError as e:
        raise ValueError("the song to retake is missing") from e
    if audio.shape[0] != t["samples"] or audio.shape[1] != 2:
        raise ValueError("the song does not match its retake data")
    cut = retake_cut(take.get("at"), len(t["codes"]))
    # The file was turned down so as not to clip: the take goes on from the
    # sound as it was made, and the whole song is levelled again at the end.
    raw = audio * (10 ** (-t["gain_db"] / 20)) if t["gain_db"] else audio
    t["cut"] = cut
    t["before"] = raw[: cut * SAMPLES_PER_FRAME].contiguous()
    t["after"] = raw[cut * SAMPLES_PER_FRAME: (cut + RETAKE_FADE) * SAMPLES_PER_FRAME].contiguous()
    del audio, raw
    spec = dict(msg.get("spec") or {})
    if spec.get("render") == "whole":
        spec["render"] = None
    with taking(t):
        result = composer.generate(rid, spec, out, cancelled)
        result = kept_take(result, out)
    result["retake"] = {"from": source, "at": round(cut / FRAME_RATE, 2), "frame": cut}
    return result


def run_song(composer, rid, msg, cancelled):
    """ops generate and retake. A generate whose spec has "keep": true
    also saves the song's take ("take" in the answer)."""
    if msg.get("op") == "retake":
        return retake(composer, rid, msg, cancelled)
    spec = msg.get("spec") or {}
    out = str(msg["out"])
    if not spec.get("keep"):
        return composer.generate(rid, spec, out, cancelled)
    with taking(None):
        result = composer.generate(rid, spec, out, cancelled)
        return kept_take(result, out)


# ---------------------------------------------------------------- protocol


def main():
    """The protocol loop. Ops: hello, load, generate, retake, cancel, unload, quit.

    `--idle-exit S` (or `"idle_exit": S` in hello) ends the worker after S
    seconds without a request, with a last line {"bye": "idle"}, so that a
    worker kept between songs gives its memory back by itself (BRIEF
    2026-12-13, "load what is needed"). 0, the default, waits for ever."""
    args = sys.argv[1:]
    models = args[args.index("--models") + 1] if "--models" in args else None
    idle = float(args[args.index("--idle-exit") + 1]) if "--idle-exit" in args else 0.0
    stdout = sys.stdout
    stdout.reconfigure(encoding="utf-8", newline="\n")
    sys.stdin.reconfigure(encoding="utf-8")
    lock = threading.Lock()

    def send(obj):
        with lock:
            stdout.write(json.dumps(obj, ensure_ascii=False) + "\n")
            stdout.flush()

    requests = queue.Queue()
    cancel = set()

    def reader():
        for line in sys.stdin:
            line = line.strip()
            if not line:
                continue
            try:
                msg = json.loads(line)
            except ValueError:
                send({"error": "not JSON"})
                continue
            if msg.get("op") == "cancel":
                cancel.add(msg.get("id"))
            else:
                requests.put(msg)
        requests.put({"op": "quit"})

    threading.Thread(target=reader, daemon=True).start()
    composer = None

    def fatal(rid, e):
        """A sticky CUDA error: every later CUDA call would fail. Say so and
        end; the app starts a new worker for the next song."""
        log(f"the GPU failed and cannot be used by this process again: {type(e).__name__}: {e}")
        send({"id": rid, "error": f"{type(e).__name__}: {e}", "kind": "gpu", "restart": True})
        send({"bye": "gpu"})
        os._exit(3)

    while True:
        try:
            msg = requests.get(timeout=idle if idle > 0 else None)
        except queue.Empty:
            log(f"no request for {idle:.0f} s: ending")
            send({"bye": "idle"})
            break
        op, rid = msg.get("op"), msg.get("id")
        if op == "quit":
            break
        if op == "hello":
            # What the GPU can do is asked from the driver while PyTorch is
            # imported; nothing is loaded.
            probe = GpuProbe() if composer is None else None
            try:
                import_torch()
            except Exception as e:  # no PyTorch in this Python
                send({"ok": False, "error": f"PyTorch: {e}", "kind": "runtime"})
                continue
            if not models or not os.path.isdir(models):
                send({"ok": False, "error": f"model folder not found: {models}", "kind": "model"})
                continue
            if msg.get("idle_exit") is not None:
                idle = max(0.0, float(msg["idle_exit"]))
            if composer is None:
                facts = gpu_facts(probe.result() if probe else None)
                tier = choose_tier(facts, os.environ.get("AMS_FLASH_TIER"), env_number("AMS_FLASH_VRAM_GB"))
                log(f"tier: {tier['reason']}")
                if tier.get("name") == "small":
                    tier = choose_tier(None)
                composer = Composer(models, send, tier, facts)
                configure_vulkan(composer, args)
            send({"ok": True, "name": "ace-music-flash", "version": VERSION, "protocol": PROTOCOL,
                  "capabilities": ["text2music", "plan", "score", "stream", "reference_abc"], **composer.info()})
        elif composer is None:
            send({"id": rid, "error": "say hello first"})
        elif op == "load":
            try:
                composer.load(rid)
                send({"id": rid, "loaded": True})
            except Exception as e:
                if gpu_broken(e):
                    fatal(rid, e)
                composer.free("lm")
                send({"id": rid, "error": f"{type(e).__name__}: {e}", "kind": kind_of(e)})
        elif op == "unload":
            composer.unload()
            send({"id": rid, "unloaded": True})
        elif op in ("generate", "retake"):
            try:
                if rid in cancel:
                    raise Cancelled()
                if not msg.get("out"):
                    raise ValueError("no output file")
                result = run_song(composer, rid, msg, lambda: rid in cancel)
                send({"id": rid, "done": True, **result})
            except Cancelled:
                send({"id": rid, "cancelled": True})
            except Exception as e:
                log(f"generate failed: {type(e).__name__}: {e}")
                if gpu_broken(e):
                    fatal(rid, e)
                send({"id": rid, "error": f"{type(e).__name__}: {e}", "kind": kind_of(e)})
            finally:
                cancel.discard(rid)
                try:
                    if torch.cuda.is_available():
                        torch.cuda.empty_cache()
                except Exception as e:  # the card failed after the answer
                    fatal(rid, e)
        else:
            send({"id": rid, "error": f"unknown op {op}"})
    if _VK is not None:
        _VK.close()
    if composer is not None:
        try:
            composer.unload()  # the host copies go back before the process ends
        except Exception:
            pass


def kind_of(e):
    """The error's kind for the app: oom (the card is full), model (a model
    file is missing or wrong), hardware (no usable GPU), disk (the disk is
    full), output (the song's file cannot be written), memory (host memory
    is short), other. A broken GPU ends the worker instead (kind gpu)."""
    if torch is not None and isinstance(e, torch.cuda.OutOfMemoryError):
        return "oom"
    if isinstance(e, HardwareError):
        return "hardware"
    if isinstance(e, OutputError):
        return "disk" if e.full else "output"
    if disk_full(e):
        return "disk"
    if isinstance(e, (FileNotFoundError, KeyError, ModelError)):
        return "model"
    if isinstance(e, MemoryError):
        return "memory"
    return "other"


if __name__ == "__main__":
    main()
