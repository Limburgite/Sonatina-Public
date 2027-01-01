"""Export an HTDemucs checkpoint to an Sonatina model package.

HTDemucs runs an STFT and an inverse STFT inside its forward pass. ONNX has no
complex tensors, so the package contains only the real-valued core network:

    inputs   mix   float32 [1, 2, L]         the time-domain segment
             mag   float32 [1, 4, F, T]      its STFT, real/imag as channels
    outputs  spec  float32 [1, S, 4, F, T]   per-source spectrogram (real/imag)
             time  float32 [1, S, 2, L]      per-source time-branch waveform

The host does the STFT before and the inverse STFT after, then adds the two
branches. This script checks that split against the unmodified PyTorch model
before writing anything, and refuses to produce a package if they disagree.

Usage:
    python export_htdemucs.py <output-dir> [--name htdemucs]

Needs: torch, demucs, onnx, onnxruntime, numpy.
"""
import argparse, hashlib, json, os, sys, time

import numpy as np
import torch

p = argparse.ArgumentParser()
p.add_argument("out")
p.add_argument("--name", default="htdemucs")
p.add_argument("--opset", type=int, default=17)
args = p.parse_args()

os.makedirs(args.out, exist_ok=True)
os.environ.setdefault("TORCH_HOME", os.path.join(args.out, "_checkpoints"))

import demucs
from demucs.pretrained import get_model
from demucs.htdemucs import HTDemucs

bag = get_model(args.name)
models = getattr(bag, "models", [bag])
if len(models) != 1 or not isinstance(models[0], HTDemucs):
    sys.exit(f"{args.name}: expected a single HTDemucs, got {[type(m).__name__ for m in models]}")
model = models[0].eval()
if not model.cac:
    sys.exit("only complex-as-channels HTDemucs models are supported")

L = int(model.segment * model.samplerate)
hop, nfft = model.hop_length, model.nfft
T = -(-L // hop)
F = nfft // 2
S = len(model.sources)
print(f"{args.name}: sources={model.sources} rate={model.samplerate} segment={L} samples nfft={nfft} hop={hop}")


class Core(torch.nn.Module):
    """The model with its (complex) STFT/ISTFT steps replaced by pass-throughs.

    Rather than copy the forward pass, the four spectral helper methods are
    overridden on this instance, so the exported graph is the installed
    Demucs code path minus those steps.
    """

    def __init__(self, m):
        super().__init__()
        self.m = m
        self._mag = None
        self._spec_out = None
        m._spec = lambda mix: self._mag               # precomputed outside
        m._magnitude = lambda z: z                    # already real/imag channels
        m._mask = lambda z, x: x                      # keep real/imag channels

        def stash(zout, length=None, scale=0):
            self._spec_out = zout
            return torch.zeros(1, dtype=zout.dtype)   # so `xt + x` leaves the time branch
        m._ispec = stash

    def forward(self, mix, mag):
        self._mag = mag
        time_out = self.m(mix)
        return self._spec_out, time_out


# A deterministic, music-like probe: harmonic tones, a decaying noise burst
# every half second and a little broadband noise.
g = torch.Generator().manual_seed(1234)
t = torch.arange(L) / model.samplerate
left = 0.3 * torch.sin(2 * np.pi * 220 * t) + 0.2 * torch.sin(2 * np.pi * 440 * t + 0.3)
right = 0.3 * torch.sin(2 * np.pi * 110 * t) + 0.15 * torch.sin(2 * np.pi * 660 * t)
burst = torch.randn(L, generator=g) * torch.exp(-((t * 2) % 1.0) * 12) * 0.3
mix = torch.stack([left + burst, right + burst])[None] + 0.01 * torch.randn(1, 2, L, generator=g)

with torch.no_grad():
    reference = model(mix)                            # untouched model, [1, S, 2, L]
    z = HTDemucs._spec(model, mix)
    mag = HTDemucs._magnitude(model, z)
assert mag.shape == (1, 4, F, T), mag.shape

core = Core(model)
with torch.no_grad():
    spec_out, time_out = core(mix, mag)
    rebuilt = time_out + HTDemucs._ispec(model, HTDemucs._mask(model, z, spec_out), L)
split_err = (rebuilt - reference).abs().max().item()
print(f"split vs original model (PyTorch): max abs diff {split_err:.3e}")
if split_err > 1e-4:
    sys.exit("the STFT-outside split does not reproduce the original model")

onnx_path = os.path.join(args.out, "model.onnx")
# The attention "fast path" is a single fused operator ONNX cannot express;
# the regular path computes the same thing from exportable primitives.
torch.backends.mha.set_fastpath_enabled(False)
t0 = time.time()
with torch.no_grad():
    torch.onnx.export(
        core, (mix, mag), onnx_path,
        input_names=["mix", "mag"], output_names=["spec", "time"],
        opset_version=args.opset, do_constant_folding=True, dynamo=False,
    )
print(f"exported in {time.time() - t0:.1f} s")

import onnx
import onnxruntime as ort

onnx.checker.check_model(onnx_path)
sess = ort.InferenceSession(onnx_path, providers=["CPUExecutionProvider"])
t0 = time.time()
o_spec, o_time = sess.run(None, {"mix": mix.numpy(), "mag": mag.numpy()})
ort_secs = time.time() - t0
with torch.no_grad():
    o_full = torch.from_numpy(o_time) + HTDemucs._ispec(model, HTDemucs._mask(model, z, torch.from_numpy(o_spec)), L)
onnx_err = (o_full - reference).abs().max().item()
peak = reference.abs().max().item()
print(f"ONNX Runtime vs original model: max abs diff {onnx_err:.3e} (signal peak {peak:.3f}), "
      f"one {L / model.samplerate:.1f} s segment in {ort_secs:.2f} s on CPU")
if onnx_err > 1e-3:
    sys.exit("the exported graph does not reproduce the original model")

# Test vectors for the host implementation (raw little-endian float32, C order).
vec = os.path.join(args.out, "testvectors")
os.makedirs(vec, exist_ok=True)
mix.numpy().astype("<f4").tofile(os.path.join(vec, "mix.f32"))             # [1, 2, L]
mag.numpy().astype("<f4").tofile(os.path.join(vec, "mag.f32"))             # [1, 4, F, T]
reference.numpy().astype("<f4").tofile(os.path.join(vec, "sources.f32"))   # [1, S, 2, L]


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for block in iter(lambda: f.read(1 << 20), b""):
            h.update(block)
    return h.hexdigest()


manifest = {
    "format": "ams-model",
    "format_version": 1,
    "id": args.name,
    "name": {"htdemucs": "HTDemucs (4 stems)", "htdemucs_ft": "HTDemucs fine-tuned"}.get(args.name, args.name),
    "task": "separation",
    "architecture": "htdemucs-core",
    "sources": list(model.sources),
    "sample_rate": model.samplerate,
    "channels": model.audio_channels,
    "segment_samples": L,
    "nfft": nfft,
    "hop": hop,
    "overlap": 0.25,
    "files": [{"name": "model.onnx", "bytes": os.path.getsize(onnx_path), "sha256": sha256(onnx_path)}],
    "license": {
        "code": "MIT (github.com/adefossez/demucs)",
        "weights": "UNCLEAR",
        "note": "The Demucs author states that the licence of the pretrained weights is not clear "
                "(the training data includes MUSDB, parts of which were usable for research only) "
                "and that he cannot grant one. Not bundled with the application; installed on request.",
    },
    "origin": {
        "checkpoint": args.name,
        "exported_with": {"demucs": demucs.__version__, "torch": torch.__version__, "onnx": onnx.__version__,
                          "opset": args.opset},
    },
    "verification": {"max_abs_diff_vs_pytorch": onnx_err, "signal_peak": peak},
}
with open(os.path.join(args.out, "manifest.json"), "w", encoding="utf-8") as f:
    json.dump(manifest, f, indent=2)
print(f"wrote {onnx_path} ({os.path.getsize(onnx_path) / 1e6:.1f} MB) and manifest.json")
