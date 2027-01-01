"""Sonatina development installation: on-demand Qwen3-ASR, no network beyond loopback."""
import base64
import contextlib
import ctypes as ct
import hashlib
import http.client
import io
import json
import math
import os
from pathlib import Path
import re
import secrets
import socket
import struct
import subprocess as sp
import sys
import threading
import time
import wave

RATE = 16000
ALIAS = "qwen3-asr-1.7b"
LANG = dict(zh="Chinese", yue="Cantonese", en="English", ja="Japanese", ko="Korean", de="German",
            fr="French", es="Spanish", pt="Portuguese")


def lifetime():
    # Keep a non-inheritable Windows job handle in this process only. Killing
    # the worker, even while the server is loading, frees the model and port.
    from ctypes import wintypes as w
    kernel = ct.WinDLL("kernel32", use_last_error=True)
    kernel.CreateJobObjectW.restype = w.HANDLE
    kernel.GetCurrentProcess.restype = w.HANDLE
    kernel.SetInformationJobObject.argtypes = [w.HANDLE, ct.c_int, w.LPVOID, w.DWORD]
    kernel.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
    job = kernel.CreateJobObjectW(None, None)
    if not job:
        raise ct.WinError(ct.get_last_error())
    # JOBOBJECT_EXTENDED_LIMIT_INFORMATION, Windows x64. LimitFlags at byte 16.
    if ct.sizeof(w.HANDLE) != 8:
        raise RuntimeError("x64 required")
    limits = ct.create_string_buffer(144)
    struct.pack_into("<I", limits, 16, 0x2000)
    if not kernel.SetInformationJobObject(job, 9, limits, len(limits)):
        raise ct.WinError(ct.get_last_error())
    if not kernel.AssignProcessToJobObject(job, kernel.GetCurrentProcess()):
        raise ct.WinError(ct.get_last_error())
    if "--watch" in sys.argv:
        def watch():
            os.read(sys.stdin.fileno(), 1)
            os._exit(2)
        threading.Thread(target=watch, daemon=True).start()


def clips(samples):
    # Split the isolated vocal at breaths. Timestamps refer to the unpadded
    # onset in the original song. Limit each prompt to avoid looping on choruses.
    block = RATE // 50
    levels = [math.sqrt(sum(v*v for v in x)/len(x))
              for i in range(0, len(samples), block) if (x := samples[i:i+block])]
    if not levels:
        return
    gate = max(60, sorted(levels)[int(len(levels)*.95)] * .038)
    runs = []
    for i, level in enumerate(levels):
        if level < gate:
            continue
        if runs and i - runs[-1][1] <= 16:
            runs[-1][1] = i+1
        else:
            runs.append([i, i+1])
    phrases = []
    for a, b in runs:
        if b-a < 9:
            continue
        if phrases and a-phrases[-1][1] < 42 and (b-a < 60 or phrases[-1][1]-phrases[-1][0] < 80):
            phrases[-1][1] = b
        else:
            phrases.append([a, b])
    for a, b in phrases:
        while b-a > 450:
            cut = min(range(a+190, min(a+436, b-65)),
                      key=lambda i: sum(levels[i-4:i+5]))
            yield a, a*block, cut*block
            a = cut
        yield a, a*block, min(len(samples), b*block)


def request(port, key, path, body=None, timeout=60):
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
    try:
        payload = None if body is None else json.dumps(body).encode()
        client.request("GET" if body is None else "POST", path, payload, {
            "Authorization": "Bearer " + key, "Content-Type": "application/json"})
        response = client.getresponse()
        data = response.read(2_000_000)
        if response.status != 200:
            raise OSError("ASR status %d" % response.status)
        return json.loads(data)
    finally:
        client.close()


@contextlib.contextmanager
def engine(root, model, gpu):
    exe = root / "runtime/llama-server.exe"
    flags = sp.CREATE_NO_WINDOW
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    key = secrets.token_hex(32)
    threads = str(max(1, min(8, (os.cpu_count() or 4)//2)))
    cmd = [exe, "-m", model / "Qwen3-ASR-1.7B-Q8_0.gguf",
           "--mmproj", model / "mmproj-Qwen3-ASR-1.7B-Q8_0.gguf",
           "--host", "127.0.0.1", "--port", str(port), "--alias", ALIAS,
           "--api-key", key, "--log-disable", "--no-warmup", "--jinja",
           "--reasoning-budget", "0", "-c", "8192", "-np", "1",
           "--cache-ram", "0", "-t", threads, "-tb", threads, "--no-webui", "--offline"]
    if gpu:
        devices = sp.run([exe, "--list-devices"], cwd=exe.parent, capture_output=True,
                         timeout=12, creationflags=flags)
        options = []
        for device, name, mb in re.findall(r"(Vulkan\d+):([^\n]*?)\(\d+ MiB, (\d+) MiB free",
                                            (devices.stdout+devices.stderr).decode(errors="replace")):
            dedicated = bool(re.search(r"NVIDIA|Radeon (RX|Pro)|Intel.*Arc", name, re.I))
            if int(mb) >= 3400:
                options.append((dedicated, int(mb), device))
        if not options:
            raise OSError("no free GPU")
        device = max(options)[2]
        print(device, flush=True)
        cmd += ["-dev", device, "--load-mode", "none"]
    else:
        cmd += ["-dev", "none", "-ngl", "0", "--no-mmproj-offload"]
    proc = sp.Popen(cmd, cwd=exe.parent, creationflags=flags, stdin=sp.DEVNULL,
                    stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    try:
        deadline = time.monotonic()+80
        while True:
            if proc.poll() is not None or time.monotonic() > deadline:
                raise OSError("engine unavailable")
            try:
                info = request(port, key, "/v1/models", timeout=1)
                if proc.poll() is None and any(x.get("id") == ALIAS for x in info["data"]):
                    break
            except (OSError, http.client.HTTPException):
                pass
            time.sleep(.10)
        yield port, key
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=10)


def decode(endpoint, samples, lang, allow_split=True, scored=False, detected=None):
    buf = io.BytesIO()
    with wave.open(buf, "wb") as w:
        w.setparams((1, 2, RATE, 0, "NONE", ""))
        w.writeframes(samples.tobytes())
    messages = [{"role": "user", "content": [{"type": "input_audio", "input_audio": {
        "data": base64.b64encode(buf.getvalue()).decode(), "format": "wav"}}]}]
    if lang in LANG:
        messages.append({"role": "assistant", "content": "language "+LANG[lang]+"<asr_text>"})
    reply = request(*endpoint, "/v1/chat/completions", {
        "model": ALIAS, "temperature": 0, "messages": messages, "logprobs": scored,
        "max_tokens": min(1024, 64+math.ceil(16*len(samples)/RATE))})["choices"][0]
    if reply.get("finish_reason") == "length":
        if allow_split and len(samples) >= RATE*4:
            n = len(samples)//2
            chunks = [decode(endpoint, x, lang, False, True) for x in (samples[:n], samples[n:])]
            text = " ".join(item[0] for item in chunks).strip()
            return (text, min(item[1] for item in chunks)) if scored else text
        return ("", -100.) if scored else ""
    text = reply["message"]["content"].strip()
    if text.startswith("language None"):
        return ("", -100.) if scored else ""
    if detected is not None and "<asr_text>" in text:
        name = text.split("<asr_text>", 1)[0].removeprefix("language ").strip().lower()
        detected.extend(code for code,value in LANG.items() if value.lower() == name)
    text = " ".join(text.split("<asr_text>")[-1].strip().split())
    if not scored:
        return text
    values = []
    for token in (reply.get("logprobs") or {}).get("content", []):
        if "<asr_text>" in token.get("token",""):
            values.clear()
        elif token.get("logprob") is not None:
            values.append(token["logprob"])
    return text, sum(values)/max(1,len(values))


def compact(text):
    return "".join(c.lower() for c in text if c.isalnum())


def clean(text):
    # Refrains separated by breaths remain independent. Suppress loops only
    # inside a decode, never deduplicate neighbouring lyric lines.
    text = re.sub(r"(.{3,60}?)\1{4,}", r"\1\1", text)
    return text.strip()


# Common short words of each language in Latin letters, as in
# crates/ams-sing/src/letters.rs.
WORDS = {code: frozenset(words.split()) for code, words in dict(
    en="the and to of in is you my i it that we me your on with for are was be this not all but so where when will from our no they their as at her his she he like just there have has never a an what",
    es="el la los las de que y en un una es mi tu se no con por para del al lo me te su como más pero sin yo está cuando donde sobre ya hay si todo sus mis nos eres soy fue",
    fr="le la les des et est un une dans je tu il elle que qui ne pas de du au aux mon ma mes ton ta tes son sa ses nous vous sur pour avec en se ce cette plus où comme mais sans sont ai y",
    de="der die das und ist ich du ein eine in den dem nicht mit von zu im auf wir mein dein sie er es so wie nur noch durch wenn aber kein für am sind war mich dich mir dir hat habe bin über aus um bei einen einem nach",
    pt="o a os as de que e em um uma é meu minha teu seu sua não com por para do da dos das no na nos nas se eu você me te como mais mas sem quando onde sobre já há tudo sou foi ao à está",
    it="il lo la gli le di che e in un una è mio tuo non con per del della nel nella si io ma come più sono ci sul alla dei",
    nl="de het een en is van in ik je niet met op te dat die voor zijn we mijn jouw maar als naar door ook nog aan er wij was hij zij om bij").items()}
KANA, HANGUL, HAN = (re.compile(f"[{r}]") for r in ("\u3041-\u30fa", "\uac00-\ud7af", "\u3400-\u9fff"))


def spoken(text, named=None):
    """The language of a reading by how it is written, or None where that
    does not tell. The model writes down German or Spanish correctly and
    calls it English all the same; told that it is English, it then
    translates the phrases. `named` is what the model said: it decides
    between Chinese, Cantonese and Japanese in Chinese characters."""
    words = re.findall(r"[^\W\d_]+", re.sub(r"[\u3000-\u9fff\uac00-\ud7af]", " ", text).lower())
    asian = "ja" if KANA.search(text) else "ko" if HANGUL.search(text) else None
    if not asian and HAN.search(text):
        asian = named if named in ("yue", "ja") else "zh"
    if asian:
        # Both kinds of writing: the song changes its language here.
        return "auto" if len(words) >= 4 and asian != "ja" else asian
    found = sorted(((sum(w in common for w in words)/max(1, len(words)), code)
                    for code, common in WORDS.items()), reverse=True)
    if len(words) >= 5 and found[0][0] >= .2 and found[0][0] >= 1.3*found[1][0]:
        return found[0][1] if found[0][1] in LANG else "auto"
    return None


def languages(readings):
    """What to tell the model for each group of phrases, from the reading of
    the whole group and the language it named. A few words tell nothing by
    themselves: they are in the language of the song, if it has only one."""
    own = [spoken(text, named) for text, named in readings]
    long = [len(compact(text)) >= 8 for text, _ in readings]
    song = {code for code, enough in zip(own, long) if code and enough}
    single = song.pop() if len(song) == 1 and "auto" not in song else None
    output = []
    for (_, named), code, enough in zip(readings, own, long):
        if not enough:
            code = single or code
        elif not code:
            code = single if single in WORDS else named
        output.append(code or "auto")
    return output


def align_words(lines, context):
    """Use whole words only, and only if a long reading corroborates the
    timing guide. Insertions at an ambiguous line boundary are not guessed."""
    from difflib import SequenceMatcher
    token = re.compile(r"[^\W_]+(?:[’'][^\W_]+)*")
    src = [(i, m) for i, line in enumerate(lines) for m in token.finditer(line)]
    dst = list(token.finditer(context))
    if min(len(src), len(dst)) < 5:
        return lines
    a = [compact(m.group()) for _,m in src]
    b = [compact(m.group()) for m in dst]
    alignment = SequenceMatcher(None, a, b, autojunk=False)
    if alignment.ratio() < .67:
        return lines
    edits = [[] for _ in lines]
    for op, i, j, x, y in alignment.get_opcodes():
        if op == "equal" or max(j-i,y-x) > 3 or i == j:
            continue
        if src[i][0] != src[j-1][0]:
            continue
        row = src[i][0]
        if op == "delete":
            # Ignore a repeated pickup or tail absent from the continuous reading.
            phrase = a[i:j]
            if a[max(0,i-len(phrase)):i] != phrase and a[j:j+len(phrase)] != phrase:
                continue
        elif i == 0 or j == len(a) or x == 0 or y == len(b) or a[i-1] != b[x-1] or a[j] != b[y]:
            continue
        replacement = context[dst[x].start():dst[y-1].end()] if x < y else ""
        edits[row].append((src[i][1].start(), src[j-1][1].end(), replacement))
    output = []
    for line, changes in zip(lines, edits):
        for start,end,chunk in reversed(changes):
            line = line[:start] + chunk + line[end:]
        line = re.sub(r"\s+([,.;!?])", r"\1", line)
        output.append(" ".join(line.split()).lstrip(".,;:!? "))
    return output


def agree(lines, context):
    """Align the longer reading to the timed guide. Keep the short take's
    punctuation and line breaks. Only change near-identical, aligned words."""
    from difflib import SequenceMatcher
    # Restrict character substitution to scripts without case or word spacing.
    # Do not silently respell a Latin word using individual letter guesses.
    cjk = re.compile(r"[\u3400-\u9fff\u3040-\u30ff\uac00-\ud7af]")
    guide = "".join(compact(s) for s in lines)
    full = compact(context)
    if not full:
        return lines
    if not cjk.search(guide+full):
        return align_words(lines, context)
    aligned = SequenceMatcher(None, guide, full, autojunk=False)
    if aligned.ratio() < 0.62:
        return lines
    replacements = {}
    blocks = aligned.get_opcodes()
    for pos, (op, a, b, x, y) in enumerate(blocks):
        if op != "replace" or b-a != y-x or b-a > 2:
            continue
        left = blocks[pos-1] if pos else None
        right = blocks[pos+1] if pos+1 < len(blocks) else None
        if not (left and right and left[0] == right[0] == "equal"
                and left[2]-left[1] >= 2 and right[2]-right[1] >= 2):
            continue
        for i,j in zip(range(a,b), range(x,y)):
            if cjk.fullmatch(guide[i]) and cjk.fullmatch(full[j]):
                replacements[i] = full[j]
    start = 0
    output = []
    for line in lines:
        word = compact(line)
        if re.fullmatch(r"[嗯啊哦唔哼哈噢]{1,6}", word) and word not in full:
            output.append("")
        else:
            chars = []
            offset = start
            for char in line:
                chars.append(replacements.get(offset, char) if char.isalnum() else char)
                offset += len(compact(char))
            output.append("".join(chars))
        start += len(word)
    return output


def accurate(endpoint, samples, lang, parts, progress):
    # Group only at existing phrase boundaries. One model, two scales.
    groups = []
    for part in parts:
        if not groups or part[2]-groups[-1][0][1] > 24*RATE or part[1]-groups[-1][-1][2] > RATE*5:
            groups.append([])
        groups[-1].append(part)
    total = sum(len(group) + 1 for group in groups)
    done = 0
    output = []
    readings = []
    progress(done, total)
    for group in groups:
        a, b = group[0][1], group[-1][2]
        detected = []
        context = clean(decode(endpoint, samples[max(0,a-6400):b+6400], lang, detected=detected))
        readings.append((context, detected[0] if detected else None))
        done += 1
        progress(done, total)
    # A breath or a short pickup alone is easy to misclassify: the language
    # comes from the readings of whole groups, not from the UI language.
    told = languages(readings) if lang == "auto" else [lang]*len(groups)
    for group, (context, _), local in zip(groups, readings, told):
        lines = []
        for onset, left, right in group:
            data = samples[max(0,left-2400):right+2400]
            text, confidence = decode(endpoint, data, local, scored=True)
            text = clean(text)
            if not compact(text) or confidence < -0.7:
                # A second window can recover a quiet onset or a cut syllable.
                alt, quality = decode(endpoint, samples[max(0,left-4800):right+4800], local, scored=True)
                alt = clean(alt)
                if compact(alt) and (quality > confidence or not compact(text)):
                    text, confidence = alt, quality
                if confidence < -0.7 and compact(text) not in compact(context):
                    text = ""
            lines.append(text)
            done += 1
            progress(done, total)
        # The language goes with every line: only what is Chinese may be put
        # into the script the user reads. "auto" where none was named.
        for (onset, _, _), text in zip(group, agree(lines, context)):
            named = local
            if lang == "auto":
                own = spoken(text, local)
                named = own if own and own != "auto" else local
            output.append([onset/50, text, named])
    return output


def installation(config, selected=None):
    # The folder picker can supply data only, never executables or DLLs.
    root = config.parent / "qwen3-asr"
    model = root / "speech" / ALIAS
    if selected is not None:
        model = selected
    elif config.is_file():
        model = Path(json.loads(config.read_text("utf8")).get("models", model))
    if not model.is_absolute() or not root.is_absolute():
        raise ValueError("absolute installation path required")
    files = json.loads(Path(__file__).with_name("qwen_asr_manifest.json").read_text("utf-8-sig"))
    for entry in files:
        name = Path(entry["Path"])
        weight = name.suffix == ".gguf"
        path = model / name.name if weight else root / name
        if not path.is_file() or path.stat().st_size != entry["Size"]:
            raise ValueError("missing component: " + name.name)
        if not weight or selected is not None:
            digest = hashlib.sha256()
            with path.open("rb") as f:
                for block in iter(lambda: f.read(1024*1024), b""):
                    digest.update(block)
            if digest.hexdigest() != entry["Hash"]:
                raise ValueError("component mismatch: " + name.name)
    if selected is not None:
        config.write_text(json.dumps({"models": str(model)}), encoding="utf8")
    return root, model


def main():
    lifetime()
    root, model = installation(Path(sys.argv[1]), Path(sys.argv[sys.argv.index("--models")+1]) if "--models" in sys.argv else None)
    with wave.open(sys.argv[2], "rb") as w:
        if w.getparams()[:3] != (1, 2, RATE):
            raise ValueError("expected mono PCM16/16k")
        samples = memoryview(w.readframes(w.getnframes())).cast("h")
    segments = list(clips(samples))
    if not segments or len(segments) > 2000:
        raise ValueError("no usable phrases")
    output = []
    for gpu in ([False] if "--cpu" in sys.argv else [True, False]):
        try:
            with engine(root, model, gpu) as endpoint:
                print("Vulkan" if gpu else "CPU", len(segments), flush=True)
                output = accurate(endpoint, samples, sys.argv[3], segments,
                                  lambda n, total: print("PROGRESS", n, total, flush=True))
            break
        except (OSError, http.client.HTTPException, KeyError, ValueError, IndexError, sp.SubprocessError) as error:
            if not gpu:
                raise
            print(type(error).__name__, "switch to CPU", flush=True)
    Path(sys.argv[4]).write_text(json.dumps(output, ensure_ascii=False), "utf8")


if __name__ == "__main__":
    main()
