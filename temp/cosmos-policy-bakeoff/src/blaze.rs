use super::*;
use blaze_rs::context::{Context as BlazeContext, ContextProperties, SimpleContext};
use blaze_rs::core::{QueueProperties, RawDevice, RawKernel, RawProgram};
use opencl_sys::*;
use std::{cell::RefCell, ffi::c_void, ptr, rc::Rc};

fn checked(code: i32) -> Result<()> {
    ensure!(code == CL_SUCCESS, "OpenCL error {code}");
    Ok(())
}
type Shape = [usize; 4];
fn shape_arg(s: Shape) -> [i32; 4] {
    s.map(|x| i32::try_from(x).expect("policy dimension"))
}

struct Memory(cl_mem);
impl Drop for Memory {
    fn drop(&mut self) {
        unsafe {
            clReleaseMemObject(self.0);
        }
    }
}
#[derive(Default)]
struct Pool {
    available: std::collections::BTreeMap<usize, Vec<Memory>>,
    bytes: usize,
}
// This pool belongs to one worker and one in-order queue. Reusing a buffer in a
// later command is safe even while earlier commands are still executing.
struct Storage {
    packs: RefCell<HashMap<(Shape, bool), Tensor>>,
    memory: Option<Memory>,
    bytes: usize,
    pool: Rc<RefCell<Pool>>,
}
impl Drop for Storage {
    fn drop(&mut self) {
        let mut pool = self.pool.borrow_mut();
        if self.bytes <= 64 << 20 {
            while pool.bytes + self.bytes > 384 << 20 {
                let Some((&capacity, _)) = pool.available.last_key_value() else {
                    break;
                };
                let buffers = pool.available.get_mut(&capacity).unwrap();
                buffers.pop();
                if buffers.is_empty() {
                    pool.available.remove(&capacity);
                }
                pool.bytes -= capacity;
            }
            pool.bytes += self.bytes;
            pool.available
                .entry(self.bytes)
                .or_default()
                .push(self.memory.take().unwrap());
        }
    }
}
#[derive(Clone)]
pub(super) struct Tensor {
    storage: Rc<Storage>,
    s: Shape,
    bf: bool,
    packed_right: bool,
    packed_left: bool,
}
impl Tensor {
    fn mem(&self) -> cl_mem {
        self.storage.memory.as_ref().unwrap().0
    }
    fn len(&self) -> usize {
        self.s.iter().product()
    }
}
pub(super) struct Blaze {
    context: SimpleContext,
    tile: [usize; 2],
    tuning: [usize; 3],
    tiled_conv: bool,
    shape_schedules: bool,
    kernels: HashMap<String, RawKernel>,
    events: Option<RefCell<Vec<(String, cl_event)>>>,
    pool: Rc<RefCell<Pool>>,
}
impl Blaze {
    pub(super) fn new() -> Result<Self> {
        let device = RawDevice::all()
            .iter()
            .find(|d| d.name().is_ok_and(|n| n.contains("RTX 5090")))
            .context("OpenCL RTX 5090 device")?;
        let profile = env::var_os("BLAZE_KERNEL_PROFILE").is_some();
        let context = SimpleContext::new(
            device,
            ContextProperties::default(),
            QueueProperties::new(false, profile),
        )?;
        let tile = match env::var("BLAZE_TILE").as_deref().unwrap_or("32x64") {
            "16x32" => [16, 32],
            "16x64" => [16, 64],
            "32x32" => [32, 32],
            "32x64" => [32, 64],
            "64x32" => [64, 32],
            "64x64" => [64, 64],
            _ => bail!("invalid BLAZE_TILE"),
        };
        let options = format!("-DWM={} -DWN={}", tile[0], tile[1]);
        let (_, kernels) =
            RawProgram::from_source_in(&context, include_str!("blaze.cl"), Some(&options))?;
        let kernels = kernels
            .into_vec()
            .into_iter()
            .map(|k| Ok((k.name()?, k)))
            .collect::<Result<_>>()?;
        eprintln!("Blaze OpenCL device: {}", device.name()?);
        Ok(Self {
            context,
            kernels,
            tile,
            tiled_conv: env::var_os("BLAZE_SCALAR_CONV").is_none(),
            shape_schedules: env::var_os("BLAZE_SHAPE_SCHEDULES").is_some(),
            tuning: [
                env::var("BLAZE_WARPS")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(8usize)
                    .clamp(1, 8),
                env::var("BLAZE_STRIPE")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1usize)
                    .max(1),
                env::var("BLAZE_SPLIT")
                    .ok()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(1usize)
                    .clamp(1, 8),
            ],
            events: profile.then(RefCell::default),
            pool: Default::default(),
        })
    }
    fn alloc(&self, s: Shape, bf: bool) -> Result<Tensor> {
        let bytes = s.iter().product::<usize>() * 4;
        ensure!(bytes > 0 && bytes / 4 <= i32::MAX as usize);
        let mut pool = self.pool.borrow_mut();
        // Adjacent token lengths reuse the same physical allocation.
        let quantum = if bytes >= 1 << 20 {
            256 << 10
        } else if bytes >= 4096 {
            4096
        } else {
            64
        };
        let bytes = bytes.next_multiple_of(quantum);
        let fit = pool
            .available
            .range(bytes..=bytes + bytes / 3)
            .next()
            .map(|(&k, _)| k);
        let bytes = fit.unwrap_or(bytes);
        let mem = if let Some(m) = pool.available.get_mut(&bytes).and_then(Vec::pop) {
            if pool.available[&bytes].is_empty() {
                pool.available.remove(&bytes);
            }
            pool.bytes -= bytes;
            m
        } else {
            let mut err = 0;
            let mem = unsafe {
                clCreateBuffer(
                    self.context.as_raw().id(),
                    CL_MEM_READ_WRITE,
                    bytes,
                    ptr::null_mut(),
                    &mut err,
                )
            };
            checked(err).with_context(|| format!("allocating {bytes} bytes"))?;
            Memory(mem)
        };
        Ok(Tensor {
            s,
            bf,
            packed_right: false,
            packed_left: false,
            storage: Rc::new(Storage {
                memory: Some(mem),
                packs: Default::default(),
                bytes,
                pool: self.pool.clone(),
            }),
        })
    }
    fn write(&self, s: Shape, bf: bool, v: &[f32]) -> Result<Tensor> {
        let x = self.alloc(s, bf)?;
        ensure!(x.len() == v.len());
        unsafe {
            checked(clEnqueueWriteBuffer(
                self.context.next_queue().id(),
                x.mem(),
                CL_TRUE,
                0,
                std::mem::size_of_val(v),
                v.as_ptr().cast(),
                0,
                ptr::null(),
                ptr::null_mut(),
            ))?;
        }
        Ok(x)
    }
    fn run(
        &self,
        name: &str,
        args: &[Arg],
        global: &[usize],
        local: Option<&[usize]>,
    ) -> Result<()> {
        let k = self.kernels[name].id();
        // OpenCL copies each argument during clSetKernelArg. The single worker
        // sets all arguments and enqueues the kernel before its next invocation.
        for (i, arg) in args.iter().enumerate() {
            let (p, len) = match arg {
                Arg::M(x) => (x as *const cl_mem as *const c_void, size_of::<cl_mem>()),
                Arg::I(x) => (x as *const i32 as *const c_void, 4),
                Arg::S(x) => (x.as_ptr().cast(), 16),
                Arg::F(x) => (x as *const f32 as *const c_void, 4),
            };
            unsafe {
                checked(clSetKernelArg(k, i as u32, len, p))?;
            }
        }
        let mut event = ptr::null_mut();
        unsafe {
            checked(clEnqueueNDRangeKernel(
                self.context.next_queue().id(),
                k,
                global.len() as u32,
                ptr::null(),
                global.as_ptr(),
                local.map_or(ptr::null(), |s| s.as_ptr()),
                0,
                ptr::null(),
                if self.events.is_some() {
                    &mut event
                } else {
                    ptr::null_mut()
                },
            ))
            .with_context(|| name.to_owned())
        }?;
        if let Some(events) = &self.events {
            events.borrow_mut().push((name.to_owned(), event));
        }
        Ok(())
    }
    fn element(
        &self,
        x: &Tensor,
        b: &Tensor,
        s: Shape,
        op: i32,
        axis: usize,
        arg: usize,
        scale: f32,
        bf: bool,
    ) -> Result<Tensor> {
        let o = self.alloc(s, bf)?;
        self.run(
            "element",
            &[
                mem(&o),
                mem(x),
                mem(b),
                shape(&o),
                shape(x),
                shape(b),
                I(op),
                I(axis as i32),
                I(arg as i32),
                F(scale),
                I(bf as i32),
            ],
            &[o.len()],
            None,
        )?;
        Ok(o)
    }
    fn swap(&self, x: &Tensor, a: usize, b: usize) -> Result<Tensor> {
        let mut s = x.s;
        s.swap(a, b);
        self.element(x, x, s, 8, a, b, 0., x.bf)
    }
    fn pack_mma(&self, x: &Tensor, right: bool) -> Result<Tensor> {
        if x.packed_left {
            ensure!(!right);
            return Ok(x.clone());
        }
        if x.packed_right {
            ensure!(right);
            return Ok(x.clone());
        }
        let key = (x.s, right);
        if let Some(p) = x.storage.packs.borrow().get(&key) {
            return Ok(p.clone());
        }
        let [u, v, h, w] = x.s;
        let count = if right {
            x.len() / 2
        } else {
            u * v * h.div_ceil(64) * 64 * w / 2
        };
        let out = self.alloc([1, 1, 1, count], false)?;
        let name = if right { "pack_mma_b" } else { "pack_mma_a" };
        self.run(
            name,
            &[mem(&out), mem(x), I(h as i32), I(w as i32)],
            &[count / if right { 2 } else { 4 }],
            None,
        )?;
        x.storage.packs.borrow_mut().insert(key, out.clone());
        Ok(out)
    }
    fn launch_mma(
        &self,
        out: &Tensor,
        a: &Tensor,
        b: &Tensor,
        dimensions: Shape,
        mode: i32,
        residual: Option<&Tensor>,
    ) -> Result<()> {
        let [batch, m, k, n] = dimensions;
        let [warps, stripe, requested] = if self.shape_schedules && self.tile == [32, 64] {
            match (dimensions, mode) {
                ([1, 1146, 2048, 4096], 0) => [4, 8, 1],
                ([1, 1146, 2048, 9216], 1) => [2, 1, 1],
                _ => self.tuning,
            }
        } else {
            self.tuning
        };
        let pieces = if batch == 1 && mode != 1 && k >= 4096 {
            requested
        } else {
            1
        };
        let partial = if pieces > 1 {
            Some(self.alloc([1, pieces, m, n], false)?)
        } else {
            None
        };
        let tiles = n / self.tile[1] * m.div_ceil(self.tile[0]);
        self.run(
            "gemm_mma",
            &[
                mem(partial.as_ref().unwrap_or(out)),
                mem(a),
                mem(b),
                I(m as i32),
                I(k as i32),
                I(n as i32),
                mem(residual.unwrap_or(out)),
                I(mode),
                I(pieces as i32),
                I(stripe as i32),
            ],
            &[tiles.div_ceil(warps) * warps * 32, pieces, batch],
            Some(&[warps * 32, 1, 1]),
        )?;
        if let Some(partial) = partial {
            self.run(
                "reduce_gemm",
                &[
                    mem(out),
                    mem(&partial),
                    mem(residual.unwrap_or(out)),
                    I((m * n) as i32),
                    I(pieces as i32),
                    I(mode),
                ],
                &[m * n],
                None,
            )?;
        }
        Ok(())
    }
    fn matmul(&self, x: &Tensor, y: &Tensor, bf: bool) -> Result<Tensor> {
        let [u, v, m, k] = x.s;
        let [p, q, h, n] = y.s;
        ensure!((u, v, k) == (p, q, h), "gemm {:?} {:?}", x.s, y.s);
        let o = self.alloc([u, v, m, n], bf)?;
        if x.bf && y.bf && bf && n % 64 == 0 && k % 16 == 0 && m >= 16 {
            let a = self.pack_mma(x, false)?;
            let b = self.pack_mma(y, true)?;
            self.launch_mma(&o, &a, &b, [u * v, m, k, n], 0, None)?;
            return Ok(o);
        }
        self.run(
            "gemm",
            &[
                mem(&o),
                mem(x),
                mem(y),
                I(m as i32),
                I(k as i32),
                I(n as i32),
                I(bf as i32),
            ],
            &[n.div_ceil(32) * 8, m.div_ceil(32) * 8, u * v],
            Some(&[8, 8, 1]),
        )?;
        Ok(o)
    }
}
enum Arg {
    M(cl_mem),
    I(i32),
    F(f32),
    S([i32; 4]),
}
use Arg::{F, I};
fn mem(x: &Tensor) -> Arg {
    Arg::M(x.mem())
}
fn shape(x: &Tensor) -> Arg {
    Arg::S(shape_arg(x.s))
}
impl Engine for Blaze {
    type Tensor = Tensor;
    fn upload(&self, bytes: &[u8], s: Shape, t: &str) -> Result<Tensor> {
        match t {
            "BF16" => self.write(
                s,
                true,
                &bf16s(bytes)
                    .into_iter()
                    .map(bf16::to_f32)
                    .collect::<Vec<_>>(),
            ),
            "F32" => self.write(s, false, &floats(bytes)),
            _ => bail!("unexpected dtype {t}"),
        }
    }
    fn apply(&self, n: &Node, a: &[Tensor]) -> Result<Tensor> {
        let x = &a[0];
        let mut s = x.s;
        let p = |i: usize| n.value[i].as_u64().unwrap() as usize;
        let kind = n.kind.as_str();
        Ok(match kind {
            "rtc_velocity" => {
                ensure!(s == [1, 1, 33, 64] && a[1].s == s && a[2].s == [1, 1, 33, 21]);
                let sigma = n.value.as_f64().context("RTC sigma")?;
                let gain = if sigma <= 0. || sigma >= 1. {
                    10.
                } else {
                    (sigma * sigma + (1. - sigma).powi(2)) / (sigma * (1. - sigma))
                };
                let o = self.alloc(s, x.bf)?;
                self.run(
                    "rtc_velocity",
                    &[
                        mem(&o),
                        mem(x),
                        mem(&a[1]),
                        mem(&a[2]),
                        F(sigma as f32),
                        F(gain as f32),
                        I(x.bf as i32),
                    ],
                    &[o.len()],
                    None,
                )?;
                o
            }
            "float" | "bf16" if kind == "float" || x.bf => Tensor {
                bf: kind == "bf16",
                ..x.clone()
            },
            "bf16" => self.element(x, x, s, 0, 0, 0, 0., true)?,
            "reshape" => Tensor {
                s: dims(n, x.len())?,
                ..x.clone()
            },
            "swap" => self.swap(x, p(0), p(1))?,
            "slice" => {
                let axis = p(0);
                s[axis] = p(2);
                self.element(x, x, s, 9, axis, p(1), 0., x.bf)?
            }
            "cat" => {
                let axis = n.value.as_u64().unwrap() as usize;
                s[axis] += a[1].s[axis];
                self.element(x, &a[1], s, 10, axis, 0, 0., x.bf)?
            }
            "add" | "mul" | "div" => {
                for (i, sz) in s.iter_mut().enumerate() {
                    let b = a[1].s[i];
                    ensure!(*sz == b || *sz == 1 || b == 1);
                    *sz = (*sz).max(b);
                }
                self.element(
                    x,
                    &a[1],
                    s,
                    match kind {
                        "add" => 1,
                        "mul" => 2,
                        _ => 3,
                    },
                    0,
                    0,
                    0.,
                    x.bf,
                )?
            }
            "scale" | "neg" | "relu" | "silu" => self.element(
                x,
                x,
                s,
                match kind {
                    "scale" => 4,
                    "neg" => 5,
                    "relu" => 6,
                    _ => 7,
                },
                0,
                0,
                n.value.as_f64().unwrap_or(0.) as f32,
                x.bf,
            )?,
            "linear_residual" | "fused_mlp" => {
                let [u, v, m, k] = s;
                ensure!(u * v == 1);
                let mut packed = self.pack_mma(x, false)?;
                let mut inner = k;
                let weight = if kind == "fused_mlp" {
                    inner = a[1].s[3];
                    let activation =
                        self.alloc([1, 1, 1, m.div_ceil(64) * 64 * inner / 2], false)?;
                    self.launch_mma(
                        &activation,
                        &packed,
                        &self.pack_mma(&a[1], true)?,
                        [1, m, k, inner],
                        1,
                        None,
                    )?;
                    packed = activation;
                    &a[2]
                } else {
                    &a[1]
                };
                let n = weight.s[3];
                let residual = a.last().unwrap();
                ensure!(weight.s == [1, 1, inner, n] && residual.s == [1, 1, m, n]);
                let out = self.alloc(residual.s, true)?;
                self.launch_mma(
                    &out,
                    &packed,
                    &self.pack_mma(weight, true)?,
                    [1, m, inner, n],
                    2,
                    Some(residual),
                )?;
                out
            }
            "norm_mma_a" => {
                let [b, h, rows, width] = s;
                ensure!(b * h == 1 && width % 16 == 0 && x.bf);
                let padded = rows.div_ceil(64) * 64;
                let out = self.alloc([1, 1, 1, padded * width / 2], false)?;
                self.run(
                    "norm_mma_a",
                    &[
                        mem(&out),
                        mem(x),
                        mem(&a[1]),
                        I(rows as i32),
                        I(width as i32),
                    ],
                    &[padded * 128],
                    Some(&[128]),
                )?;
                Tensor {
                    s,
                    bf: true,
                    packed_left: true,
                    ..out
                }
            }
            "packed_weight" => {
                ensure!(x.bf && s[2] % 16 == 0 && s[3] % 64 == 0);
                let packed = self.pack_mma(x, true)?;
                Tensor {
                    s,
                    bf: true,
                    packed_right: true,
                    ..packed
                }
            }
            "dual_rope" => {
                ensure!(s == [1, 1, 1146, 4096]);
                let out = self.alloc([1, 1, 1146, 2048], false)?;
                self.run(
                    "dual_rope",
                    &[
                        mem(&out),
                        mem(x),
                        mem(&a[1]),
                        mem(&a[2]),
                        mem(&a[3]),
                        mem(&a[4]),
                        mem(&a[5]),
                        mem(&a[6]),
                        I(573),
                    ],
                    &[x.len() / 2],
                    Some(&[64]),
                )?;
                out
            }
            "dual_gqa" => {
                let pos = a[1].s[1];
                let neg = a[3].s[1];
                let tiles = (573 + pos.max(neg)).div_ceil(16);
                let entries = 2 * 8 * tiles * 1024;
                let pk = self.alloc([1, 1, 1, entries * 2], false)?;
                self.run(
                    "pack_kv",
                    &[
                        mem(&pk),
                        mem(x),
                        mem(&a[1]),
                        mem(&a[2]),
                        mem(&a[3]),
                        mem(&a[4]),
                        I(573),
                        I(pos as i32),
                        I(neg as i32),
                        I(tiles as i32),
                    ],
                    &[entries],
                    None,
                )?;
                let out = self.alloc([1, 1, 1146, 2048], true)?;
                self.run(
                    "dual_gqa",
                    &[
                        mem(&out),
                        mem(x),
                        mem(&pk),
                        I(573),
                        I(pos as i32),
                        I(neg as i32),
                        I(tiles as i32),
                    ],
                    &[573usize.div_ceil(16) * 32, 16, 2],
                    Some(&[32, 1, 1]),
                )?;
                out
            }
            "gqa" => {
                let rows = s[1];
                let keys = a[1].s[1];
                ensure!(s == [1, rows, 16, 128] && a[1].s == [1, keys, 8, 128] && a[2].s == a[1].s);
                let o = self.alloc([1, 1, rows, 2048], true)?;
                self.run(
                    "gqa",
                    &[
                        mem(&o),
                        mem(x),
                        mem(&a[1]),
                        mem(&a[2]),
                        I(rows as i32),
                        I(keys as i32),
                    ],
                    &[rows.div_ceil(16) * 32, 16],
                    Some(&[32, 1]),
                )?;
                o
            }
            "norm_rotary" => {
                ensure!(
                    s[3] == 128 && a[2].len() == s[1] * 128 && a[3].len() == a[2].len(),
                    "rotary dimensions {:?} {:?}",
                    s,
                    a[2].s
                );
                let o = self.alloc(s, true)?;
                self.run(
                    "norm_rotary",
                    &[
                        mem(&o),
                        mem(x),
                        mem(&a[1]),
                        mem(&a[2]),
                        mem(&a[3]),
                        I(s[2] as i32),
                    ],
                    &[x.len() / 2],
                    Some(&[64]),
                )?;
                o
            }
            "relu_squared" => {
                let o = self.alloc(s, true)?;
                self.run("relu_squared", &[mem(&o), mem(x)], &[x.len()], None)?;
                o
            }
            "matmul" => self.matmul(x, &a[1], x.bf)?,
            "embedding" => {
                let ids: Vec<u32> = serde_json::from_value(n.value.clone())?;
                ensure!(ids.iter().all(|i| (*i as usize) < x.s[2]));
                let width = s[3];
                let o = self.alloc([1, 1, ids.len(), width], x.bf)?;
                let ids = self.write(
                    [1, 1, 1, ids.len()],
                    false,
                    &ids.iter().map(|&v| v as f32).collect::<Vec<_>>(),
                )?;
                self.run(
                    "embed",
                    &[mem(&o), mem(x), mem(&ids), I(width as i32)],
                    &[o.len()],
                    None,
                )?;
                o
            }
            "vae_patch" => {
                ensure!(s[0] == 1 && s[1] >= 48 && s[2] == 12 && s[3] >= 19 && x.bf);
                ensure!(a[1].len() == 48 && a[2].len() == 48);
                let o = self.alloc([1, 1, 60, 192], true)?;
                self.run(
                    "vae_patch",
                    &[mem(&o), mem(x), mem(&a[1]), mem(&a[2]), I(s[3] as i32)],
                    &[o.len()],
                    None,
                )?;
                o
            }
            "patch_image" => {
                ensure!(s == [1, 48, 12, 19]);
                let o = self.alloc([1, 1, 60, 192], x.bf)?;
                self.run(
                    "patch",
                    &[mem(&o), mem(x), I(s[3] as i32)],
                    &[o.len()],
                    None,
                )?;
                o
            }
            "norm" | "wan_norm" => {
                let wan = kind == "wan_norm";
                let axis = if wan { 1 } else { 3 };
                let width = s[axis];
                let stride = s[axis + 1..].iter().product::<usize>();
                let o = self.alloc(s, x.bf)?;
                self.run(
                    "normalize",
                    &[
                        mem(&o),
                        mem(x),
                        mem(&a[1]),
                        I(width as i32),
                        I(stride as i32),
                        I(wan as i32),
                        I(x.bf as i32),
                    ],
                    &[o.len() / width * 64],
                    Some(&[64]),
                )?;
                o
            }
            "conv" => {
                let w = &a[1];
                let (step, pad, right) = (p(0), p(1), p(2));
                let o = self.alloc(
                    [
                        s[0],
                        w.s[0],
                        (s[2] + 2 * pad + right - w.s[2]) / step + 1,
                        (s[3] + 2 * pad + right - w.s[3]) / step + 1,
                    ],
                    x.bf,
                )?;
                let tiled = self.tiled_conv && s[0] == 1 && w.s[0] % 4 == 0 && w.s[2..] == [3, 3];
                let work = if tiled {
                    vec![o.s[2] * o.s[3], w.s[0] / 4]
                } else {
                    vec![o.len()]
                };
                self.run(
                    if tiled {
                        "convolution3x3"
                    } else {
                        "convolution"
                    },
                    &[
                        mem(&o),
                        mem(x),
                        mem(w),
                        mem(&a[2]),
                        shape(&o),
                        shape(x),
                        shape(w),
                        I(step as i32),
                        I(pad as i32),
                        I(x.bf as i32),
                    ],
                    &work,
                    None,
                )?;
                o
            }
            "short_pool" => {
                let (step, t, ch) = (p(0), p(1), p(2));
                let o = self.alloc([s[0], ch, s[2] / step, s[3] / step], x.bf)?;
                self.run(
                    "pool",
                    &[
                        mem(&o),
                        mem(x),
                        shape(&o),
                        shape(x),
                        I(step as i32),
                        I(t as i32),
                        I(x.bf as i32),
                    ],
                    &[o.len()],
                    None,
                )?;
                o
            }
            "causal_attention" | "attention_probs" | "vae_attention" => {
                let k = self.swap(&a[1], 2, 3)?;
                let score = self.matmul(x, &k, false)?;
                let mut score = self.element(
                    &score,
                    &score,
                    score.s,
                    4,
                    0,
                    0,
                    1. / (s[3] as f32).sqrt(),
                    false,
                )?;
                if kind == "causal_attention" {
                    score = self.element(&score, &a[3], score.s, 1, 0, 0, 0., false)?;
                }
                let probs_only = kind == "attention_probs";
                let o = self.alloc(score.s, probs_only && x.bf)?;
                let width = o.s[3];
                self.run(
                    "softmax_rows",
                    &[mem(&o), mem(&score), I(width as i32), I(o.bf as i32)],
                    &[o.len() / width * 64],
                    Some(&[64]),
                )?;
                if probs_only {
                    o
                } else {
                    self.matmul(&o, &a[2], x.bf)?
                }
            }
            _ => bail!("unknown Blaze op {kind}"),
        })
    }
    fn download(&self, x: &Tensor) -> Result<Vec<f32>> {
        ensure!(!x.packed_right && !x.packed_left);
        let mut values = vec![0.; x.len()];
        unsafe {
            checked(clEnqueueReadBuffer(
                self.context.next_queue().id(),
                x.mem(),
                CL_TRUE,
                0,
                x.len() * 4,
                values.as_mut_ptr().cast(),
                0,
                ptr::null(),
                ptr::null_mut(),
            ))?;
        }
        Ok(values)
    }
    fn sync(&self) -> Result<()> {
        self.context.finish_all()?;
        if let Some(events) = &self.events {
            let mut totals = HashMap::<String, (usize, f64)>::new();
            for (name, event) in events.borrow_mut().drain(..) {
                let mut start = 0_u64;
                let mut end = 0_u64;
                unsafe {
                    let a = clGetEventProfilingInfo(
                        event,
                        CL_PROFILING_COMMAND_START,
                        8,
                        (&mut start as *mut u64).cast(),
                        ptr::null_mut(),
                    );
                    let b = clGetEventProfilingInfo(
                        event,
                        CL_PROFILING_COMMAND_END,
                        8,
                        (&mut end as *mut u64).cast(),
                        ptr::null_mut(),
                    );
                    clReleaseEvent(event);
                    checked(a)?;
                    checked(b)?;
                }
                let entry = totals.entry(name).or_default();
                entry.0 += 1;
                entry.1 += (end - start) as f64 * 1e-9;
            }
            if !totals.is_empty() {
                eprintln!("CL_KERNELS {}", serde_json::to_string(&totals)?);
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tuning {
    use super::*;
    use std::time::Instant;
    #[test]
    #[ignore = "requires exclusive RTX 5090"]
    fn rtc_guides_only_future_reference_channels() -> Result<()> {
        let gpu = Blaze::new()?;
        let shape = [1, 1, 33, 64];
        let latent = gpu.write(shape, true, &vec![0.5; 33 * 64])?;
        let velocity = gpu.write(shape, true, &vec![0.25; 33 * 64])?;
        let mut prefix = vec![0.; 33 * 21];
        prefix[0] = 3.;
        for (row, weight) in [(1, 1.), (2, 0.25)] {
            prefix[row * 21..row * 21 + 20].fill(1.);
            prefix[row * 21 + 20] = weight;
        }
        let packed = gpu.write([1, 1, 33, 21], false, &prefix)?;
        for (sigma, gain) in [(1.0f32, 3.0), (0.5, 2.), (0.125, 3.)] {
            let node = Node {
                kind: "rtc_velocity".into(),
                args: vec![],
                value: serde_json::json!(sigma),
                stage: "sampler".into(),
            };
            let corrected =
                gpu.apply(&node, &[velocity.clone(), latent.clone(), packed.clone()])?;
            for (i, got) in gpu.download(&corrected)?.into_iter().enumerate() {
                let weight = if i % 64 < 20 {
                    prefix[i / 64 * 21 + 20]
                } else {
                    0.
                };
                let expected = 0.25 - gain * weight * (1.0 - (0.5 - sigma * 0.25));
                ensure!(
                    got == bf16::from_f32(expected).to_f32(),
                    "RTC sigma {sigma}, channel index {i}"
                );
            }
        }
        Ok(())
    }
    // The final partial row tile exercises both fragment layout and zero padding.
    #[test]
    #[ignore = "requires exclusive RTX 5090"]
    fn packed_mlp_matches_integer_reference() -> Result<()> {
        let gpu = Blaze::new()?;
        let (m, k, n) = (65usize, 32usize, 64usize);
        let input: Vec<f32> = (0..m * k).map(|i| (i % 5) as f32 - 2.).collect();
        let weight: Vec<f32> = (0..k * n).map(|i| (i % 3) as f32 - 1.).collect();
        let a = gpu.write([1, 1, m, k], true, &input)?;
        let w = gpu.write([1, 1, k, n], true, &weight)?;
        let identity: Vec<f32> = (0..n * n)
            .map(|i| if i / n == i % n { 1. } else { 0. })
            .collect();
        let down = gpu.write([1, 1, n, n], true, &identity)?;
        let residual = gpu.write([1, 1, m, n], true, &vec![1.; m * n])?;
        let out = gpu.apply(
            &Node {
                kind: "fused_mlp".into(),
                args: vec![],
                value: Value::Null,
                stage: "denoiser".into(),
            },
            &[a, w, down, residual],
        )?;
        let actual = gpu.download(&out)?;
        for row in 0..m {
            for col in 0..n {
                let value = (0..k)
                    .map(|j| input[row * k + j] * weight[j * n + col])
                    .sum::<f32>()
                    .max(0.);
                ensure!(
                    actual[row * n + col] == value * value + 1.,
                    "row {row}, column {col}"
                );
            }
        }
        Ok(())
    }
    #[test]
    #[ignore = "requires exclusive RTX 5090"]
    fn profile_shapes() -> Result<()> {
        let mut gpu = Blaze::new()?;
        let mut output = Vec::new();
        for m in [573usize, 1146] {
            for (k, n, mode) in [
                (2048, 1024, 0),
                (2048, 2048, 0),
                (2048, 4096, 0),
                (2048, 9216, 1),
                (9216, 2048, 2),
            ] {
                let a = gpu.write(
                    [1, 1, 1, m.div_ceil(64) * 64 * k / 2],
                    false,
                    &vec![f32::from_bits(0x3d803d80); m.div_ceil(64) * 64 * k / 2],
                )?;
                let b = gpu.write(
                    [1, 1, 1, k * n / 2],
                    false,
                    &vec![f32::from_bits(0x3d803d80); k * n / 2],
                )?;
                let out_len = if mode == 1 {
                    m.div_ceil(64) * 64 * n / 2
                } else {
                    m * n
                };
                let out = gpu.alloc([1, 1, 1, out_len], false)?;
                let res = gpu.write([1, 1, m, n], false, &vec![0.; m * n])?;
                for warps in [1usize, 2, 4, 8] {
                    for stripe in [1usize, 4, 8, 16, 1024] {
                        let splits = if k == 9216 {
                            &[1usize, 2, 4, 8][..]
                        } else {
                            &[1usize][..]
                        };
                        for &split in splits {
                            gpu.tuning = [warps, stripe, split];
                            gpu.launch_mma(&out, &a, &b, [1, m, k, n], mode, Some(&res))?;
                            gpu.sync()?;
                            let now = Instant::now();
                            for _ in 0..6 {
                                gpu.launch_mma(&out, &a, &b, [1, m, k, n], mode, Some(&res))?;
                            }
                            gpu.sync()?;
                            output.push(serde_json::json!({"m":m,"k":k,"n":n,"mode":mode,"tile":gpu.tile,"config":gpu.tuning,"seconds":now.elapsed().as_secs_f64()/6.}));
                        }
                    }
                }
            }
        }
        let dest = std::env::var("BLAZE_TUNE_OUTPUT")?;
        fs::write(dest, serde_json::to_vec(&output)?)?;
        Ok(())
    }
}
