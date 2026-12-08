use anyhow::{Context, Result, bail, ensure};
use half::bf16;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::HashMap,
    env, fs,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
struct Source {
    file: PathBuf,
    offset: u64,
    size: usize,
    shape: Vec<usize>,
    dtype: String,
}
#[derive(Clone, Deserialize)]
struct Node {
    kind: String,
    args: Vec<usize>,
    value: Value,
    #[serde(default)]
    stage: String,
}
#[derive(Deserialize)]
struct Graph {
    nodes: Vec<Node>,
    outputs: HashMap<String, usize>,
}

trait Engine {
    type Tensor: Clone;
    fn upload(&self, data: &[u8], shape: [usize; 4], dtype: &str) -> Result<Self::Tensor>;
    fn apply(&self, node: &Node, args: &[Self::Tensor]) -> Result<Self::Tensor>;
    fn download(&self, tensor: &Self::Tensor) -> Result<Vec<f32>>;
    fn sync(&self) -> Result<()>;
}

fn dims(n: &Node, count: usize) -> Result<[usize; 4]> {
    let values: Vec<i64> = serde_json::from_value(n.value.clone())?;
    let mut shape: [usize; 4] = [1; 4];
    let mut inferred = None;
    ensure!(values.len() == 4);
    for (i, &v) in values.iter().enumerate() {
        if v == -1 {
            ensure!(inferred.is_none());
            inferred = Some(i);
        } else {
            shape[i] = usize::try_from(v)?;
            ensure!(shape[i] > 0);
        }
    }
    if let Some(i) = inferred {
        shape[i] = count / shape.iter().product::<usize>();
    }
    ensure!(shape.iter().product::<usize>() == count);
    Ok(shape)
}

fn bf16s(bytes: &[u8]) -> Vec<bf16> {
    bytes
        .chunks_exact(2)
        .map(|p| bf16::from_le_bytes([p[0], p[1]]))
        .collect()
}
fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|p| f32::from_le_bytes(p.try_into().unwrap()))
        .collect()
}

#[cfg(feature = "blaze")]
#[path = "blaze.rs"]
mod blaze_engine;
#[cfg(feature = "candle")]
mod candle_engine {
    use super::*;
    use candle_core::{DType, Device, Tensor};
    pub struct Candle(pub Device);
    impl Engine for Candle {
        type Tensor = Tensor;
        fn upload(&self, b: &[u8], s: [usize; 4], t: &str) -> Result<Tensor> {
            Ok(match t {
                "BF16" => Tensor::from_vec(bf16s(b), s.as_slice(), &self.0)?,
                "F32" => Tensor::from_vec(floats(b), s.as_slice(), &self.0)?,
                _ => bail!("unsupported {t}"),
            })
        }
        fn apply(&self, n: &Node, a: &[Tensor]) -> Result<Tensor> {
            let x = &a[0];
            let p = |i: usize| n.value[i].as_u64().unwrap() as usize;
            Ok(match n.kind.as_str() {
                "bf16" => x.to_dtype(DType::BF16)?,
                "float" => x.to_dtype(DType::F32)?,
                "reshape" => x
                    .contiguous()?
                    .reshape(dims(n, x.elem_count())?.as_slice())?,
                "swap" => x.transpose(p(0), p(1))?,
                "slice" => x.narrow(p(0), p(1), p(2))?,
                "cat" => Tensor::cat(&[x, &a[1]], n.value.as_u64().unwrap() as usize)?,
                "add" => x.broadcast_add(&a[1])?,
                "mul" => x.broadcast_mul(&a[1])?,
                "scale" => (x * n.value.as_f64().context("scalar")?)?,
                "neg" => x.neg()?,
                "relu" => x.relu()?,
                "silu" => x.silu()?,
                "matmul" => x.contiguous()?.matmul(&a[1].contiguous()?)?,
                "embedding" => {
                    let ids: Vec<u32> = serde_json::from_value(n.value.clone())?;
                    let l = ids.len();
                    let idx = Tensor::from_vec(ids, l, &self.0)?;
                    x.reshape((x.dim(2)?, 2048))?
                        .index_select(&idx, 0)?
                        .reshape((1, 1, l, 2048))?
                }
                "patch_image" => x
                    .pad_with_zeros(3, 0, 1)?
                    .reshape((48, 6, 2, 10, 2))?
                    .permute((1, 3, 2, 4, 0))?
                    .contiguous()?
                    .reshape((1, 1, 60, 192))?,
                "causal_attention" => {
                    let q = x.to_dtype(DType::F32)?.contiguous()?;
                    let k = a[1].to_dtype(DType::F32)?.transpose(2, 3)?.contiguous()?;
                    let score = (q.matmul(&k)? / 128f64.sqrt())?.broadcast_add(&a[3])?;
                    let prob = score.broadcast_sub(&score.max_keepdim(3)?)?.exp()?;
                    prob.broadcast_div(&prob.sum_keepdim(3)?)?
                        .matmul(&a[2].to_dtype(DType::F32)?.contiguous()?)?
                        .to_dtype(x.dtype())?
                }
                "div" => x.broadcast_div(&a[1])?,
                "wan_norm" => {
                    let f = x.to_dtype(DType::F32)?;
                    let denom = f.sqr()?.sum_keepdim(1)?.sqrt()?.clamp(1e-12f32, f32::MAX)?;
                    (f.broadcast_div(&denom)?.to_dtype(x.dtype())? * (x.dim(1)? as f64).sqrt())?
                        .broadcast_mul(&a[1])?
                }
                "conv" => {
                    let x = if p(2) == 1 {
                        x.pad_with_zeros(2, 0, 1)?.pad_with_zeros(3, 0, 1)?
                    } else {
                        x.clone()
                    };
                    x.contiguous()?
                        .conv2d(&a[1], p(1), p(0), 1, 1)?
                        .broadcast_add(&a[2])?
                }
                "short_pool" => {
                    let (b, c, h, w) = x.dims4()?;
                    let (s, t, out) = (p(0), p(1), p(2));
                    let z = x
                        .reshape((c, h / s, s, w / s, s))?
                        .permute((0, 2, 4, 1, 3))?
                        .contiguous()?
                        .reshape((c, 1, s * s, h / s * w / s))?;
                    let z = if t == 2 {
                        z.pad_with_zeros(1, 1, 0)?
                    } else {
                        z
                    };
                    z.reshape((out, c * t * s * s / out, h / s, w / s))?
                        .mean_keepdim(1)?
                        .reshape((b, out, h / s, w / s))?
                }
                "vae_attention" => {
                    let q = x.to_dtype(DType::F32)?.contiguous()?;
                    let k = a[1].to_dtype(DType::F32)?.transpose(2, 3)?.contiguous()?;
                    let score = (q.matmul(&k)? / (q.dim(3)? as f64).sqrt())?;
                    let prob = score.broadcast_sub(&score.max_keepdim(3)?)?.exp()?;
                    prob.broadcast_div(&prob.sum_keepdim(3)?)?
                        .matmul(&a[2].to_dtype(DType::F32)?.contiguous()?)?
                        .to_dtype(x.dtype())?
                }
                "norm" => {
                    let f = x.to_dtype(DType::F32)?;
                    let scale = (f.sqr()?.mean_keepdim(3)? + 1e-5)?.sqrt()?.recip()?;
                    f.broadcast_mul(&scale)?
                        .broadcast_mul(&a[1].to_dtype(DType::F32)?)?
                        .to_dtype(x.dtype())?
                }
                "attention_probs" => {
                    let q = x.to_dtype(DType::F32)?.contiguous()?;
                    let k = a[1].to_dtype(DType::F32)?.transpose(2, 3)?.contiguous()?;
                    let scores = (q.matmul(&k)? / 128f64.sqrt())?;
                    let exp = scores.broadcast_sub(&scores.max_keepdim(3)?)?.exp()?;
                    exp.broadcast_div(&exp.sum_keepdim(3)?)?
                        .to_dtype(x.dtype())?
                }
                k => bail!("unknown operation {k}"),
            })
        }
        fn download(&self, x: &Tensor) -> Result<Vec<f32>> {
            Ok(x.to_dtype(DType::F32)?.flatten_all()?.to_vec1()?)
        }
        fn sync(&self) -> Result<()> {
            Ok(self.0.synchronize()?)
        }
    }
}

#[cfg(feature = "burn")]
mod burn_engine {
    use super::*;
    use burn::tensor::{DType, Device, FloatDType, Tensor, TensorData, activation};
    pub struct Burn(pub Device);
    impl Engine for Burn {
        type Tensor = Tensor<4>;
        fn upload(&self, b: &[u8], s: [usize; 4], t: &str) -> Result<Tensor<4>> {
            Ok(match t {
                "BF16" => Tensor::from_data(TensorData::new(bf16s(b), s), (&self.0, DType::BF16)),
                "F32" => Tensor::from_data(TensorData::new(floats(b), s), (&self.0, DType::F32)),
                _ => bail!("unsupported {t}"),
            })
        }
        fn apply(&self, n: &Node, a: &[Tensor<4>]) -> Result<Tensor<4>> {
            let x = a[0].clone();
            let p = |i: usize| n.value[i].as_u64().unwrap() as usize;
            Ok(match n.kind.as_str() {
                "bf16" => x.cast(FloatDType::BF16),
                "float" => x.cast(FloatDType::F32),
                "reshape" => {
                    let shape = dims(n, x.dims().iter().product())?;
                    x.reshape(shape)
                }
                "swap" => x.swap_dims(p(0), p(1)),
                "slice" => x.slice_dim(p(0), p(1)..p(1) + p(2)),
                "cat" => Tensor::cat(vec![x, a[1].clone()], n.value.as_u64().unwrap() as usize),
                "add" => x + a[1].clone(),
                "mul" => x * a[1].clone(),
                "scale" => x * n.value.as_f64().context("scalar")?,
                "neg" => -x,
                "relu" => activation::relu(x),
                "silu" => x.clone() * activation::sigmoid(x),
                "matmul" => x.matmul(a[1].clone()),
                "embedding" => {
                    let ids: Vec<i32> = serde_json::from_value(n.value.clone())?;
                    let l = ids.len();
                    let idx = Tensor::from_data(TensorData::new(ids, [l]), &self.0);
                    x.select(2, idx)
                }
                "patch_image" => x
                    .pad((0, 1, 0, 0), 0.)
                    .reshape([48, 6, 2, 10, 2])
                    .permute([1, 3, 2, 4, 0])
                    .reshape([1, 1, 60, 192]),
                "causal_attention" => {
                    let scores = x
                        .cast(FloatDType::F32)
                        .matmul(a[1].clone().cast(FloatDType::F32).transpose())
                        / 128f32.sqrt()
                        + a[3].clone();
                    activation::softmax(scores, 3)
                        .matmul(a[2].clone().cast(FloatDType::F32))
                        .cast(FloatDType::BF16)
                }
                "div" => x / a[1].clone(),
                "wan_norm" => {
                    let channels = x.dims()[1];
                    let f = x.cast(FloatDType::F32);
                    let denom = (f.clone() * f.clone()).sum_dim(1).sqrt().clamp_min(1e-12);
                    (f / denom).cast(FloatDType::BF16) * (channels as f32).sqrt() * a[1].clone()
                }
                "conv" => {
                    use burn::tensor::{module::conv2d, ops::ConvOptions};
                    let x = if p(2) == 1 {
                        x.pad((0, 1, 0, 1), 0.)
                    } else {
                        x
                    };
                    conv2d(
                        x,
                        a[1].clone(),
                        None,
                        ConvOptions::new([p(0); 2], [p(1); 2], [1; 2], 1),
                    ) + a[2].clone()
                }
                "short_pool" => {
                    let [b, c, h, w] = x.dims();
                    let (s, t, out) = (p(0), p(1), p(2));
                    let z = x
                        .reshape([c, h / s, s, w / s, s])
                        .permute([0, 2, 4, 1, 3])
                        .reshape([c, 1, s * s, h / s * w / s]);
                    let z = if t == 2 {
                        Tensor::cat(vec![z.clone().zeros_like(), z], 1)
                    } else {
                        z
                    };
                    z.reshape([out, c * t * s * s / out, h / s, w / s])
                        .mean_dim(1)
                        .reshape([b, out, h / s, w / s])
                }
                "vae_attention" => {
                    let width = x.dims()[3];
                    let score = x
                        .cast(FloatDType::F32)
                        .matmul(a[1].clone().cast(FloatDType::F32).transpose())
                        / (width as f32).sqrt();
                    activation::softmax(score, 3)
                        .matmul(a[2].clone().cast(FloatDType::F32))
                        .cast(FloatDType::BF16)
                }
                "norm" => {
                    let f = x.cast(FloatDType::F32);
                    let scale = ((f.clone() * f.clone()).mean_dim(3) + 1e-5).sqrt().recip();
                    (f * scale * a[1].clone().cast(FloatDType::F32)).cast(FloatDType::BF16)
                }
                "attention_probs" => {
                    let scores = x
                        .cast(FloatDType::F32)
                        .matmul(a[1].clone().cast(FloatDType::F32).transpose())
                        / 128f32.sqrt();
                    activation::softmax(scores, 3).cast(FloatDType::BF16)
                }
                k => bail!("unknown operation {k}"),
            })
        }
        fn download(&self, x: &Tensor<4>) -> Result<Vec<f32>> {
            Ok(x.clone().cast(FloatDType::F32).into_data().try_to_vec()?)
        }
        fn sync(&self) -> Result<()> {
            self.0.sync().map_err(|e| anyhow::anyhow!("{e:?}"))
        }
    }
}

fn execute<E: Engine>(engine: E, dir: &Path, backend: &str) -> Result<()> {
    let graph: Graph = serde_json::from_slice(&fs::read(dir.join("graph.json"))?)?;
    let files: HashMap<String, Source> =
        serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
    let mut tensors: HashMap<usize, E::Tensor> = HashMap::new();
    let mut uses = vec![0; graph.nodes.len()];
    for n in &graph.nodes {
        for &i in &n.args {
            uses[i] += 1;
        }
    }
    for &i in graph.outputs.values() {
        uses[i] += 1;
    }
    for (idx, n) in graph.nodes.iter().enumerate() {
        let result = if n.kind == "load" {
            let name = n.value.as_str().context("tensor name")?;
            let src = files.get(name).with_context(|| format!("missing {name}"))?;
            let mut f = fs::File::open(&src.file)?;
            f.seek(SeekFrom::Start(src.offset))?;
            let mut data = vec![0; src.size];
            f.read_exact(&mut data)?;
            let mut shape = [1; 4];
            shape[4 - src.shape.len()..].copy_from_slice(&src.shape);
            engine.upload(&data, shape, &src.dtype)?
        } else {
            let args = n
                .args
                .iter()
                .map(|i| tensors[i].clone())
                .collect::<Vec<_>>();
            engine
                .apply(n, &args)
                .with_context(|| format!("node {idx} {}", n.kind))?
        };
        tensors.insert(idx, result);
        for &i in &n.args {
            uses[i] -= 1;
            if uses[i] == 0 {
                tensors.remove(&i);
            }
        }
    }
    for (name, i) in graph.outputs {
        let values = engine.download(&tensors[&i])?;
        ensure!(values.iter().all(|v| v.is_finite()), "nonfinite {name}");
        fs::write(
            dir.join(format!("{backend}-{name}.f32")),
            values
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect::<Vec<_>>(),
        )?;
    }
    Ok(())
}

pub fn diagnose() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    ensure!(
        args.len() == 4 && args[1] == "--backend",
        "usage: denoiser --backend candle|burn|blaze CAPTURE_BRANCH_DIR"
    );
    let path = Path::new(&args[3]);
    match args[2].as_str() {
        #[cfg(feature = "blaze")]
        "blaze" => execute(blaze_engine::Blaze::new()?, path, "blaze"),
        #[cfg(feature = "candle")]
        "candle" => execute(
            candle_engine::Candle(candle_core::Device::new_cuda(0)?),
            path,
            "candle",
        ),
        #[cfg(feature = "burn")]
        "burn" => execute(
            burn_engine::Burn(burn::tensor::Device::cuda(0)),
            path,
            "burn",
        ),
        _ => bail!("backend not enabled"),
    }
}

#[derive(Clone, PartialEq)]
pub struct Input {
    pub bytes: Vec<u8>,
    pub shape: [usize; 4],
    pub dtype: &'static str,
}
pub struct RequestInputs {
    pub tensors: HashMap<String, Input>,
    pub tokens: HashMap<String, Vec<u32>>,
}
pub trait Policy {
    fn infer(&mut self, request: &RequestInputs) -> Result<Vec<f32>>;
}
const BRANCHES: [&str; 2] = ["conditional", "unconditional"];

// One entry per guidance branch. Store only the tensors consumed outside the
// text-only subgraph. Image, state and sampled trajectories never enter it.
struct TextEntry<T> {
    tokens: Vec<u32>,
    inputs: HashMap<String, Input>,
    outputs: HashMap<usize, T>,
}

struct Resident<E: Engine> {
    engine: E,
    graph: Graph,
    constants: HashMap<usize, E::Tensor>,
    dynamic: Vec<usize>,
    uses: Vec<usize>,
    probes: HashMap<usize, PathBuf>,
    dump_dir: Option<PathBuf>,
    text_branch: Vec<Option<usize>>,
    text_boundary: Vec<bool>,
    text_entries: [Option<TextEntry<E::Tensor>>; 2],
}

fn read_source<E: Engine>(engine: &E, src: &Source) -> Result<E::Tensor> {
    let mut file = fs::File::open(&src.file)?;
    file.seek(SeekFrom::Start(src.offset))?;
    let mut bytes = vec![0; src.size];
    file.read_exact(&mut bytes)?;
    let mut s = [1; 4];
    ensure!(src.shape.len() <= 4);
    s[4 - src.shape.len()..].copy_from_slice(&src.shape);
    engine.upload(&bytes, s, &src.dtype)
}

impl<E: Engine> Resident<E> {
    fn new(engine: E, dir: &Path, reuse_text: bool) -> Result<Self> {
        let graph: Graph = serde_json::from_slice(&fs::read(dir.join("graph.json"))?)?;
        let files: HashMap<String, Source> =
            serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
        let mut is_dynamic = vec![false; graph.nodes.len()];
        let mut fixed_uses = vec![0usize; graph.nodes.len()];
        let mut uses = vec![0usize; graph.nodes.len()];
        let mut dynamic = Vec::new();
        for (i, n) in graph.nodes.iter().enumerate() {
            is_dynamic[i] =
                n.kind == "input" || n.kind == "embedding" || n.args.iter().any(|&j| is_dynamic[j]);
            if is_dynamic[i] {
                dynamic.push(i);
            }
            for &j in &n.args {
                if is_dynamic[i] {
                    uses[j] += 1;
                } else {
                    fixed_uses[j] += 1;
                }
            }
        }
        for &i in graph.outputs.values() {
            uses[i] += 1;
        }
        let mut constants: HashMap<usize, E::Tensor> = HashMap::new();
        for (i, n) in graph.nodes.iter().enumerate() {
            if is_dynamic[i] {
                continue;
            }
            let t = if n.kind == "load" {
                let name = n.value.as_str().context("weight")?;
                read_source(&engine, &files[name]).with_context(|| name.to_owned())?
            } else {
                let inputs = n
                    .args
                    .iter()
                    .map(|j| constants[j].clone())
                    .collect::<Vec<_>>();
                engine.apply(n, &inputs)?
            };
            constants.insert(i, t);
            for &j in &n.args {
                fixed_uses[j] -= 1;
                if fixed_uses[j] == 0 && uses[j] == 0 {
                    constants.remove(&j);
                }
            }
        }
        engine.sync()?;
        let dump_dir = env::var_os("COSMOS_DUMP").map(PathBuf::from);
        let mut probes = HashMap::new();
        if let Some(output) = &dump_dir {
            let ids: HashMap<String, usize> =
                serde_json::from_slice(&fs::read(dir.join("probes.json"))?)?;
            for (name, i) in ids {
                probes.insert(i, output.join(format!("{name}.f32")));
            }
        }
        let mut dependencies = vec![0u8; graph.nodes.len()];
        let mut text_boundary = vec![false; graph.nodes.len()];
        if reuse_text && dump_dir.is_none() {
            for (i, n) in graph.nodes.iter().enumerate() {
                let key = n.value.as_str().unwrap_or("");
                let own = if matches!(n.kind.as_str(), "input" | "embedding") {
                    BRANCHES
                        .iter()
                        .position(|b| key.split('_').next() == Some(*b))
                        .map_or(4, |branch| 1 << branch)
                } else {
                    0
                };
                dependencies[i] = n.args.iter().fold(own, |mask, &j| mask | dependencies[j]);
                for &j in &n.args {
                    if dependencies[i] != dependencies[j] {
                        text_boundary[j] = true;
                    }
                }
            }
            for &i in graph.outputs.values() {
                text_boundary[i] = true;
            }
        }
        let text_branch = dependencies
            .into_iter()
            .map(|mask| match mask {
                1 => Some(0),
                2 => Some(1),
                _ => None,
            })
            .collect();
        Ok(Self {
            engine,
            graph,
            constants,
            dynamic,
            uses,
            probes,
            dump_dir,
            text_branch,
            text_boundary,
            text_entries: [None, None],
        })
    }
}

impl<E: Engine> Policy for Resident<E> {
    fn infer(&mut self, request: &RequestInputs) -> Result<Vec<f32>> {
        let mut live: HashMap<usize, E::Tensor> = HashMap::new();
        let mut uses = self.uses.clone();
        let rtc = if let Some(src) = request.tensors.get("rtc_prefix") {
            ensure!(
                self.dynamic
                    .iter()
                    .filter(|&&i| self.graph.nodes[i].kind == "rtc_velocity")
                    .count()
                    == 16,
                "RTC requires all 16 hooks; rebuild the policy graph"
            );
            Some(self.engine.upload(&src.bytes, src.shape, src.dtype)?)
        } else {
            None
        };
        let profile = env::var_os("COSMOS_PROFILE").is_some();
        if let Some(dir) = &self.dump_dir {
            fs::write(
                dir.join("tokens.json"),
                serde_json::to_vec(&request.tokens)?,
            )?;
        }
        let mut timing = HashMap::<&str, f64>::new();
        let mut stage = "";
        let mut since = std::time::Instant::now();
        let hit = std::array::from_fn::<_, 2, _>(|b| {
            self.text_entries[b].as_ref().is_some_and(|entry| {
                request.tokens.get(BRANCHES[b]) == Some(&entry.tokens)
                    && entry
                        .inputs
                        .iter()
                        .all(|(name, old)| request.tensors.get(name) == Some(old))
            })
        });
        let mut fresh = [HashMap::new(), HashMap::new()];
        for &i in &self.dynamic {
            if let Some(b) = self.text_branch[i] {
                if hit[b] {
                    if self.text_boundary[i] {
                        live.insert(
                            i,
                            self.text_entries[b].as_ref().unwrap().outputs[&i].clone(),
                        );
                    }
                    continue;
                }
            }
            let n = &self.graph.nodes[i];
            if profile && stage != n.stage {
                self.engine.sync()?;
                if !stage.is_empty() {
                    *timing.entry(stage).or_default() += since.elapsed().as_secs_f64();
                }
                stage = &n.stage;
                since = std::time::Instant::now();
            }
            let key = n.value.as_str().unwrap_or("");
            let value = if n.kind == "input" {
                let src = request
                    .tensors
                    .get(key)
                    .with_context(|| format!("missing {key}"))?;
                self.engine.upload(&src.bytes, src.shape, src.dtype)?
            } else {
                let args = n
                    .args
                    .iter()
                    .map(|j| live.get(j).unwrap_or_else(|| &self.constants[j]).clone())
                    .collect::<Vec<_>>();
                if n.kind == "rtc_velocity" {
                    if let Some(prefix) = &rtc {
                        let mut args = args;
                        args.push(prefix.clone());
                        self.engine.apply(n, &args)?
                    } else {
                        args[0].clone()
                    }
                } else if n.kind == "embedding" {
                    let ids = request.tokens.get(key).context("token ids")?;
                    self.engine.apply(
                        &Node {
                            value: serde_json::to_value(ids)?,
                            ..n.clone()
                        },
                        &args,
                    )?
                } else {
                    self.engine
                        .apply(n, &args)
                        .with_context(|| format!("node {i} {}", n.kind))?
                }
            };
            if let Some(path) = self.probes.get(&i) {
                fs::write(
                    path,
                    self.engine
                        .download(&value)?
                        .into_iter()
                        .flat_map(f32::to_le_bytes)
                        .collect::<Vec<_>>(),
                )?;
            }
            if let Some(b) = self.text_branch[i] {
                if self.text_boundary[i] {
                    fresh[b].insert(i, value.clone());
                }
            }
            live.insert(i, value);
            for &j in &n.args {
                uses[j] -= 1;
                if uses[j] == 0 {
                    live.remove(&j);
                }
            }
        }
        let values = self.engine.download(&live[&self.graph.outputs["action"]])?;
        for (b, outputs) in fresh.into_iter().enumerate() {
            if !outputs.is_empty() {
                let inputs = request
                    .tensors
                    .iter()
                    .filter(|(name, _)| name.split('_').next() == Some(BRANCHES[b]))
                    .map(|(name, tensor)| (name.clone(), tensor.clone()))
                    .collect();
                self.text_entries[b] = Some(TextEntry {
                    tokens: request.tokens[BRANCHES[b]].clone(),
                    inputs,
                    outputs,
                });
            }
        }
        if profile {
            self.engine.sync()?;
            *timing.entry(stage).or_default() += since.elapsed().as_secs_f64();
            eprintln!("GPU_PROFILE {}", serde_json::to_string(&timing)?);
        }
        Ok(values)
    }
}

pub fn open(backend: &str, path: &Path) -> Result<Box<dyn Policy>> {
    match backend {
        #[cfg(feature = "blaze")]
        "blaze" => Ok(Box::new(Resident::new(
            blaze_engine::Blaze::new()?,
            path,
            env::var_os("BLAZE_DISABLE_TEXT_CACHE").is_none(),
        )?)),
        #[cfg(feature = "candle")]
        "candle" => Ok(Box::new(Resident::new(
            candle_engine::Candle(candle_core::Device::new_cuda(0)?),
            path,
            false,
        )?)),
        #[cfg(feature = "burn")]
        "burn" => Ok(Box::new(Resident::new(
            burn_engine::Burn(burn::tensor::Device::cuda(0)),
            path,
            false,
        )?)),
        _ => bail!("backend not compiled: {backend}"),
    }
}
