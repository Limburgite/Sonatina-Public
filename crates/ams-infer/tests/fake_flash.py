"""A stand-in for the ACE Music v1 Flash worker (workers/acemusic), for
testing the client without a GPU: it speaks the same JSON-lines protocol, goes through the same stages, publishes a stream
file as the real one does and writes a short 32-bit float WAV.

Captions with special meaning (anything else writes a quiet tone):
  crash        log "boom" and exit with status 3 once some sound was
               published (the .part and .pcm files stay, as after a real crash)
  hang         ignore everything (cancel and quit too) for a minute
  oom          fail with an out-of-memory error while loading the DiT
  full         fail as a full disk does while writing the file
  loud         a stream that goes over full scale; the file is scaled down
  slow         every step takes 0.25 s instead of 0.02 s
  wait:<stage> stop at the first step of <stage> (load, plan, score, music,
               text, diffusion, decode) until cancelled

  echo         the words received come back in the plan's caption and in the
               score, so a test can see what was sent

Requests with "keep": true also write `<song>.take` (a small JSON here)
and name it in "take". The op "retake" writes a song of the original's
length whose sound up to the point is the original's and a different tone
after it, and answers with "retake": {"from", "at", "frame"}.

Flags (the tests write copies of this file with them switched on):
  REFUSE  answer hello as a Python without PyTorch would
  TIER    tell the hardware tier in hello
"""

import json
import math
import os
import queue
import struct
import sys
import threading
import time

REFUSE = False
TIER = False
RATE = 48000


class Cancelled(Exception):
    pass


def wav_header(frames):
    data = frames * 8
    return (b"RIFF" + struct.pack("<I", 36 + data) + b"WAVE" + b"fmt " + struct.pack("<IHHIIHH", 16, 3, 2, RATE, RATE * 8, 8, 32)
            + b"data" + struct.pack("<I", data))


def main():
    args = sys.argv[1:]
    idle = float(args[args.index("--idle-exit") + 1]) if "--idle-exit" in args else 0.0
    out = sys.stdout
    out.reconfigure(encoding="utf-8", newline="\n")
    sys.stdin.reconfigure(encoding="utf-8")
    lock = threading.Lock()

    def send(obj):
        with lock:
            out.write(json.dumps(obj, ensure_ascii=False) + "\n")
            out.flush()

    requests = queue.Queue()
    cancel = set()

    def reader():
        for line in sys.stdin:
            if not line.strip():
                continue
            msg = json.loads(line)
            if msg.get("op") == "cancel":
                cancel.add(msg.get("id"))
            else:
                requests.put(msg)
        requests.put({"op": "quit"})

    threading.Thread(target=reader, daemon=True).start()
    print("fake flash worker started", file=sys.stderr, flush=True)
    said_hello = False
    while True:
        try:
            msg = requests.get(timeout=idle if idle > 0 else None)
        except queue.Empty:
            print(f"no request for {idle} s: ending", file=sys.stderr, flush=True)
            send({"bye": "idle"})
            break
        op, rid = msg.get("op"), msg.get("id")
        if op == "quit":
            break
        if op == "hello":
            if REFUSE:
                send({"ok": False, "error": "PyTorch: No module named 'torch'", "kind": "runtime"})
                continue
            if msg.get("idle_exit") is not None:
                idle = float(msg["idle_exit"])
            said_hello = True
            hello = {"ok": True, "name": "ace-music-flash", "version": "fake", "protocol": 1, "capabilities": ["text2music", "plan", "score", "stream"],
                     "torch": "none", "device": "cuda", "gpu": "Fake GPU", "vram_gb": 8.0, "precisions": ["int4"], "something_new": {"a": 1}}
            if TIER:
                hello["tier"] = {"name": "8gb", "lm": "int4", "dit": "bf16", "render": "staged", "vram_gb": 8.0, "reason": "an 8 GB card"}
            send(hello)
        elif not said_hello:
            send({"id": rid, "error": "say hello first"})
        elif op == "load":
            for i, what in enumerate(("lm", "dit", "decoder", "done")):
                send({"id": rid, "stage": "load", "what": what, "step": i, "of": 3})
            send({"id": rid, "loaded": True})
        elif op == "unload":
            send({"id": rid, "unloaded": True})
        elif op in ("generate", "retake"):
            try:
                spec = dict(msg.get("spec") or {})
                if op == "retake":
                    spec["retake"] = msg.get("take") or {}
                result = generate(rid, spec, msg["out"], send, lambda: rid in cancel)
                send({"id": rid, "done": True, **result})
            except Cancelled:
                send({"id": rid, "cancelled": True})
            except MemoryError as e:
                send({"id": rid, "error": f"OutOfMemoryError: {e}", "kind": "oom"})
            except (OSError, ValueError) as e:
                send({"id": rid, "error": f"{type(e).__name__}: {e}", "kind": "other"})
            finally:
                cancel.discard(rid)
        else:
            send({"id": rid, "error": f"unknown op {op}"})


def generate(rid, spec, out, send, cancelled):
    caption = spec.get("caption", "")
    if caption == "hang":
        time.sleep(60)
        raise Cancelled()
    wait = caption[5:] if caption.startswith("wait:") else None
    delay = 0.25 if caption == "slow" else 0.02
    part, pcm = out + ".part", out + ".pcm"

    def step(stage, **fields):
        send({"id": rid, "stage": stage, **fields})
        if wait == stage:
            until = time.time() + 20
            while not cancelled() and time.time() < until:
                time.sleep(0.01)
        time.sleep(delay)
        if cancelled():
            raise Cancelled()

    started = time.time()
    take = spec.get("retake")
    before = []
    if take is not None:
        state = json.load(open(take["state"], encoding="utf-8"))
        raw = open(take["from"], "rb").read()
        source = list(struct.unpack(f"<{(len(raw) - 44) // 4}f", raw[44:]))[0::2]
        cut = int(float(take["at"]) * 25) // 2 * 2
        if not 2 <= cut <= len(source) * 25 // RATE - 2:
            raise ValueError("the retake point must be inside the song")
        before = source[: cut * 1920]
        spec["duration"] = state["secs"]
    try:
        step("load", what="lm", step=0, of=3)
        duration = float(spec.get("duration") or 0) or 30.0
        # "echo" anywhere: the words received come back in the plan.
        plan = {"bpm": spec.get("bpm") or 96, "caption": f"{caption}\n{spec.get('lyrics', '')}" if "echo" in caption else caption, "duration": duration, "keyscale": spec.get("key") or "A minor",
                "language": spec.get("language") or "en", "timesignature": spec.get("time_signature") or "4"}
        for tokens in (20, 40, 60):
            step("plan", attempt=1, tokens=tokens)
        send({"id": rid, "plan": plan, "attempts": 1})
        score = None
        if spec.get("abc"):
            for tokens in (100, 200):
                step("score", tokens=tokens, of=8192)
            score = "X:1\nT:fake\nM:4/4\nK:Am\nA2 c2 e2 a2|\n"
            if "echo" in caption:
                score += "w: " + spec.get("lyrics", "").splitlines()[-1] + "\n"
            send({"id": rid, "score": score})
        for i in range(1, 5):
            step("music", step=i * 100, of=400, seconds=duration * i / 4)
        step("load", what="dit", step=1, of=3)
        if caption == "oom":
            raise MemoryError("the DiT needs about 3.3 GB of free GPU memory and 1.2 GB is free")
        step("load", what="decoder", step=2, of=3)
        send({"id": rid, "stage": "load", "what": "done", "step": 3, "of": 3})
        step("text", step=1, of=2)
        step("text", step=2, of=2)
        windows = 2
        for w in range(1, windows + 1):
            for s in range(1, 5):
                step("diffusion", step=(w - 1) * 4 + s, of=4 * windows, window=w, windows=windows)
        # The sound: what is asked for, at most 3 s, in pieces as the decoder
        # makes them.
        frames = len(before) + int(RATE * min(duration, 3.0) - len(before)) if take is not None else int(RATE * min(duration, 3.0))
        loud = caption == "loud"
        amplitude = 1.6 if loud else 0.2
        pitch = 330 if take is not None else 220
        tone = before + [amplitude * math.sin(2 * math.pi * pitch * i / RATE) for i in range(len(before), frames)]
        stream = open(pcm, "wb") if spec.get("stream") else None
        wav = open(part, "wb")
        wav.write(wav_header(frames))
        gain = 1.0 / amplitude if loud else 1.0
        pieces = 4
        written = 0
        try:
            for p in range(1, pieces + 1):
                end = frames * p // pieces
                chunk = tone[written:end]
                if stream is not None:
                    stream.write(struct.pack(f"<{len(chunk) * 2}f", *[x for v in chunk for x in (v, v)]))
                    stream.flush()
                    send({"id": rid, "pcm": {"file": pcm, "samples": end}})
                wav.write(struct.pack(f"<{len(chunk) * 2}f", *[x * gain for v in chunk for x in (v, v)]))
                written = end
                if caption == "crash":
                    print("boom: the fake worker crashed on purpose", file=sys.stderr, flush=True)
                    os._exit(3)
                if caption == "full" and p == 2:
                    raise OSError(28, "No space left on device")
                step("decode", step=p, of=pieces, window=min(windows, 1 + (p - 1) * windows // pieces), windows=windows)
        finally:
            wav.close()
            if stream is not None:
                stream.close()
        os.replace(part, out)
    except BaseException:
        for leftover in (part, pcm):
            try:
                os.remove(leftover)
            except OSError:
                pass
        raise
    seed = spec.get("seed")
    seed = (4321 if take is not None else 1234) if seed is None or seed < 0 else seed
    total = time.time() - started
    extra = {}
    if spec.get("keep") or take is not None:
        extra["take"] = os.path.splitext(out)[0] + ".take"
        with open(extra["take"], "w", encoding="utf-8") as f:
            json.dump({"secs": frames / RATE, "seed": seed}, f)
    if take is not None:
        extra["retake"] = {"from": take["from"], "at": cut / 25, "frame": cut}
    return {**extra, "file": out, "seed": seed, "secs": frames / RATE, "timing": {"load": 0.1, "plan": 0.1, "score": 0.0, "music": 0.1, "text": 0.0, "diffusion": 0.2,
            "decode": 0.1, "total": total, "first_audio": total * 0.8}, "peak_vram_gb": 4.4, "peaks_gib": {"plan": [2.25, 2.31], "decode": [4.4, 5.6]},
            "language": plan["language"], "plan": plan, "plan_text": "bpm: 96", "score": score, "frames": 400, "ended": "limit", "precision": "int4",
            "int4_kernel": True, "loop_depth": 2, "lm_tokens_per_second": 125.0, "render": "staged", "windows": windows, "plan_attempts": 1,
            "gain_db": round(20 * math.log10(gain), 2) if loud else 0.0, "vram_gib": 8.0}


if __name__ == "__main__":
    main()
