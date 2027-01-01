"""Vulkan GEMM for staged Flash inference. Uses the same pinned GGML pair
as the speech runtime. All GGML objects are opaque except ggml_init_params.
Do not pass GPU pointers to the host transfer API.
"""
import ctypes as C
from pathlib import Path
import math
import os
import time
import weakref

P, S, I, L = C.c_void_p, C.c_size_t, C.c_int, C.c_int64

class _Params(C.Structure):
    _fields_ = [('mem_size', S), ('mem_buffer', P), ('no_alloc', C.c_bool)]

def _fn(lib, name, result, *args):
    f = getattr(lib, 'ggml_' + name)
    f.restype, f.argtypes = result, args
    return f

def _required(p):
    if not p:
        raise RuntimeError('Vulkan resource allocation failed')
    return p

class _Graph:
    """One immutable 2-D weight and one activation shape; allocations
    live until the shape changes or the parent inference stage ends."""
    def __init__(self, engine, w, rows):
        self.v = engine
        self.ctx = self.buf = None
        self.source = weakref.ref(w)
        self.rows = rows
        self.n, self.k = map(int, w.shape)
        self.memory = 2*self.n*self.k + 4*(self.n+self.k)*rows + 131072
        try:
            self.ctx = _required(engine.init(_Params(131072, None, True)))
            self.graph = _required(engine.graph(self.ctx, 32, False))
            self.w = _required(engine.tensor(self.ctx, 1, self.k, self.n))
            self.x = _required(engine.tensor(self.ctx, 0, self.k, rows))
            self.y = _required(engine.matmul(self.ctx, self.w, self.x))
            if not engine.supports(engine.device, self.y):
                raise ValueError('unsupported Vulkan matrix operation')
            engine.expand(self.graph, self.y)
            self.buf = _required(engine.alloc(self.ctx, engine.device))
            weight = w.detach().half().contiguous()
            if not math.isfinite(float(weight.abs().amax())):
                raise ValueError('nonfinite FP16 weights')
            engine.put(self.w, weight.data_ptr(), 0, 2*self.n*self.k)
        except Exception:
            self.close()
            raise

    def close(self):
        if self.buf:
            self.v.release(self.buf)
            self.buf = None
        if self.ctx:
            self.v.free(self.ctx)
            self.ctx = None

    def run(self, x, bias):
        v = self.v
        if x.device.type != 'cpu' or x.numel()!=self.k*self.rows:
            raise ValueError('invalid activation dimensions')
        src = x.detach().float().contiguous()
        dst = src.new_empty((*x.shape[:-1], self.n))
        v.put(self.x, src.data_ptr(), 0, 4*self.rows*self.k)
        if v.compute(v.device, self.graph) != 0:
            raise RuntimeError('Vulkan graph calculation failed')
        v.get(self.y, dst.data_ptr(), 0, 4*self.rows*self.n)
        if bias is not None:
            dst.add_(bias)
        if not math.isfinite(float(dst.abs().amax())):
            raise ValueError('nonfinite Vulkan product')
        return dst.to(x.dtype)

class VulkanLinear:
    def __init__(self, runtime, log):
        self.device = None
        self.log = log
        self.cache = {}
        self.used = self.calls = 0
        self.active = False
        self.fast = (True, True)
        path = Path(runtime)
        if not path.is_absolute():
            raise ValueError('expected absolute runtime folder')
        self.base = base = C.CDLL(str(path / 'ggml-base.dll'))
        self.vk = vk = C.CDLL(str(path / 'ggml-vulkan.dll'))
        count = _fn(vk,'backend_vk_get_device_count',I)
        desc = _fn(vk,'backend_vk_get_device_description',None,I,P,S)
        memory = _fn(vk,'backend_vk_get_device_memory',None,I,C.POINTER(S),C.POINTER(S))
        start = _fn(vk,'backend_vk_init',P,S)
        self.init = _fn(base,'init',P,_Params)
        self.graph = _fn(base,'new_graph_custom',P,P,S,C.c_bool)
        self.expand = _fn(base,'build_forward_expand',None,P,P)
        self.tensor = _fn(base,'new_tensor_2d',P,P,I,L,L)
        self.matmul = _fn(base,'mul_mat',P,P,P,P)
        self.supports = _fn(base,'backend_supports_op',C.c_bool,P,P)
        self.alloc = _fn(base,'backend_alloc_ctx_tensors',P,P,P)
        self.put = _fn(base,'backend_tensor_set',None,P,P,S,S)
        self.get = _fn(base,'backend_tensor_get',None,P,P,S,S)
        self.compute = _fn(base,'backend_graph_compute',I,P,P)
        self.release = _fn(base,'backend_buffer_free',None,P)
        self.free = _fn(base,'free',None,P)
        self.stop = _fn(base,'backend_free',None,P)
        choices = []
        for i in range(count()):
            buf = C.create_string_buffer(512)
            desc(i, buf, len(buf))
            label = buf.value.decode('utf8','replace')
            free, total = S(), S()
            memory(i, C.byref(free), C.byref(total))
            name = label.lower()
            if not any(n in name for n in ('amd','radeon','intel','arc ')):
                continue
            if free.value < 768*2**20:
                continue
            discrete = int(any(n in name for n in ('radeon rx','radeon pro',' arc','arc(tm)')))
            choices.append((discrete,free.value,i,label))
        if not choices:
            raise RuntimeError('no eligible Intel or AMD Vulkan device')
        _, free, index, self.name = max(choices)
        self.limit = min(2600*2**20, free//2)
        self.device = _required(start(index))
        log(f'Vulkan adapter {index}: {self.name} (budget {self.limit//2**20} MiB)')

    def clear(self):
        self.active = False
        for g in self.cache.values():
            g.close()
        self.cache.clear()
        self.used = 0

    def close(self):
        self.clear()
        if self.device:
            self.stop(self.device)
            self.device = None

    def apply(self, x, w, bias):
        if not self.active or w.ndim != 2 or x.device.type!='cpu' or w.device.type!='cpu':
            return None
        n,k = w.shape
        rows = x.numel()//k
        if rows<32 or k!=x.shape[-1] or k%64 or n%64 or n*k<2048*2048 or rows>4096:
            return None
        if not self.fast[int(rows>=224)]:
            return None
        key = id(w)
        g = self.cache.get(key)
        if g is not None and (g.source() is not w or g.rows!=rows):
            self.used -= g.memory
            g.close()
            del self.cache[key]
            g = None
        if g is None:
            if self.used+2*n*k+4*rows*(n+k)+131072>self.limit:
                return None
            g = _Graph(self,w,rows)
            self.cache[key] = g
            self.used += g.memory
        out = g.run(x,bias)
        self.calls += 1
        return out

    def calibrate(self, torch):
        """Compare cached, synchronous products including copies and casts.
        Keep the CPU when PCIe/driver costs erase the speedup."""
        from statistics import median
        rand = torch.Generator(device='cpu').manual_seed(971)
        with torch.inference_mode():
            weight = (torch.randn((6144,2048),generator=rand)*0.02).bfloat16()
            self.active = True
            results = []
            try:
                for rows in (96, 384):
                    x = torch.randn((rows,2048),generator=rand).bfloat16()
                    gpu_times, cpu_times = [], []
                    for i in range(4):
                        t = time.perf_counter()
                        got = self.apply(x, weight, None)
                        end = time.perf_counter()
                        want = torch.nn.functional.linear(x, weight)
                        done = time.perf_counter()
                        if i:
                            gpu_times.append(end-t)
                            cpu_times.append(done-end)
                    err = float((got.float()-want.float()).norm()/want.float().norm())
                    if not math.isfinite(err) or err>0.012:
                        raise ValueError(f'Vulkan relative error {err}')
                    cpu, gpu = median(cpu_times), median(gpu_times)
                    self.log(f'Vulkan check {rows} rows: GPU {gpu*1e3:.2f} ms CPU {cpu*1e3:.2f} ms error {err:.6f}')
                    results.append(gpu < 0.85*cpu)
            finally:
                self.clear()
                self.calls = 0
            return results
