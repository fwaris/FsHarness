use super::*;
use anyhow::bail;
use half::bf16;
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{Read, Seek, SeekFrom, Write},
};

#[derive(Serialize)]
pub struct Source {
    file: PathBuf,
    offset: u64,
    size: usize,
    shape: Vec<usize>,
    dtype: String,
}
#[derive(Deserialize)]
struct Entry {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [u64; 2],
}
type Manifest = BTreeMap<String, Source>;

fn json_file(path: &Path) -> Result<Value> {
    Ok(serde_json::from_reader(
        File::open(path).with_context(|| path.display().to_string())?,
    )?)
}
fn header(file: &mut File) -> Result<(BTreeMap<String, Entry>, u64)> {
    let mut bytes = [0; 8];
    file.read_exact(&mut bytes)?;
    let n = u64::from_le_bytes(bytes);
    ensure!(
        n <= 100_000_000 && 8 + n <= file.metadata()?.len(),
        "invalid safetensors header"
    );
    let mut h: serde_json::Map<String, Value> = serde_json::from_reader(file.take(n))?;
    h.remove("__metadata__");
    Ok((serde_json::from_value(Value::Object(h))?, 8 + n))
}
struct Constants {
    file: File,
    path: PathBuf,
}
impl Constants {
    fn store(&mut self, bytes: &[u8], shape: Vec<usize>, dtype: &str) -> Result<Source> {
        let offset = self.file.stream_position()?;
        self.file.write_all(bytes)?;
        Ok(Source {
            file: self.path.clone(),
            offset,
            size: bytes.len(),
            shape,
            dtype: dtype.into(),
        })
    }
    fn floats(&mut self, values: &[f32], shape: Vec<usize>, bf: bool) -> Result<Source> {
        ensure!(shape.iter().product::<usize>() == values.len());
        if bf {
            self.store(
                &values
                    .iter()
                    .flat_map(|&x| bf16::from_f32(x).to_le_bytes())
                    .collect::<Vec<_>>(),
                shape,
                "BF16",
            )
        } else {
            self.store(
                &values
                    .iter()
                    .flat_map(|x| x.to_le_bytes())
                    .collect::<Vec<_>>(),
                shape,
                "F32",
            )
        }
    }
}

fn add_weights(
    model: &Path,
    needed: &BTreeSet<String>,
    blob: &mut Constants,
    manifest: &mut Manifest,
) -> Result<()> {
    let dir = model.join("transformer");
    let index = json_file(&dir.join("diffusion_pytorch_model.safetensors.index.json"))?;
    let map = index["weight_map"]
        .as_object()
        .context("missing transformer weight map")?;
    let shards: BTreeSet<_> = map
        .values()
        .map(|v| v.as_str().context("invalid shard name"))
        .collect::<Result<_>>()?;
    for shard in shards {
        let path = dir.join(shard);
        let mut file = File::open(&path)?;
        let (entries, start) = header(&mut file)?;
        for (name, entry) in entries {
            if !needed.contains(&name) {
                continue;
            }
            let [a, b] = entry.data_offsets;
            let mut src = Source {
                file: path.clone(),
                offset: start + a,
                size: usize::try_from(b.checked_sub(a).context("invalid weight range")?)?,
                shape: entry.shape,
                dtype: entry.dtype,
            };
            ensure!(
                src.dtype == "BF16"
                    && src.size == 2 * src.shape.iter().product::<usize>()
                    && start + b <= file.metadata()?.len(),
                "invalid {name}"
            );
            if name.starts_with("action_proj_") {
                ensure!(src.shape.first() == Some(&34));
                src.size /= 34;
                src.offset += 33 * src.size as u64;
                src.shape = if name.contains(".fc.") {
                    if name.starts_with("action_proj_in.") {
                        vec![64, 2048]
                    } else {
                        vec![2048, 64]
                    }
                } else {
                    vec![*src.shape.last().unwrap()]
                };
                ensure!(src.size == 2 * src.shape.iter().product::<usize>());
            }
            manifest.insert(name, src);
        }
    }
    let path = model.join("vae/diffusion_pytorch_model.safetensors");
    let mut file = File::open(&path)?;
    let (entries, start) = header(&mut file)?;
    for (name, w) in entries {
        let key = format!("vae.{name}");
        if !needed.contains(&key) {
            continue;
        }
        let [a, b] = w.data_offsets;
        ensure!(
            w.dtype == "BF16"
                && b >= a
                && b - a == 2 * w.shape.iter().product::<usize>() as u64
                && start + b <= file.metadata()?.len()
        );
        let src = if let [o, c, t, h, width] = w.shape.as_slice() {
            // For a single observed frame, the causal temporal history is zero.
            ensure!(*t > 0);
            let plane = h * width * 2;
            let mut raw = vec![0; (b - a) as usize];
            file.seek(SeekFrom::Start(start + a))?;
            file.read_exact(&mut raw)?;
            let mut last = Vec::with_capacity(o * c * plane);
            for group in raw.chunks_exact(t * plane) {
                last.extend_from_slice(&group[(t - 1) * plane..]);
            }
            blob.store(&last, vec![*o, *c, *h, *width], "BF16")?
        } else {
            let shape = if name.ends_with("bias") || name.ends_with("gamma") {
                vec![1, w.shape.iter().product(), 1, 1]
            } else {
                w.shape
            };
            Source {
                file: path.clone(),
                offset: start + a,
                size: (b - a) as usize,
                shape,
                dtype: w.dtype,
            }
        };
        manifest.insert(key, src);
    }
    Ok(())
}
fn add_constants(model: &Path, blob: &mut Constants, m: &mut Manifest) -> Result<()> {
    let vae = json_file(&model.join("vae/config.json"))?;
    for key in ["latents_mean", "latents_std"] {
        let values: Vec<f32> = serde_json::from_value(vae[key].clone())?;
        m.insert(
            format!("vae.{key}"),
            blob.floats(&values, vec![1, 48, 1, 1], false)?,
        );
    }
    for (mask, clean, n, fixed) in [
        ("action_mask", "clean_action", 33, 1),
        ("video_mask_tokens", "clean_video", 540, 60),
    ] {
        let shape = if n == 33 { vec![1, n, 1] } else { vec![n, 1] };
        let values: Vec<_> = (0..n).map(|i| if i < fixed { 0. } else { 1. }).collect();
        m.insert(mask.into(), blob.floats(&values, shape, true)?);
        m.insert(
            clean.into(),
            blob.floats(
                &values.iter().map(|x| 1. - x).collect::<Vec<_>>(),
                vec![n, 1],
                false,
            )?,
        );
    }
    let valid: Vec<_> = (0..540 * 192)
        .map(|i| {
            if i / 192 % 10 == 9 && i / 48 % 2 == 1 {
                0.
            } else {
                1.
            }
        })
        .collect();
    m.insert(
        "video_valid".into(),
        blob.floats(&valid, vec![540, 192], false)?,
    );
    let channels: Vec<_> = (0..64).map(|i| if i < 20 { 1. } else { 0. }).collect();
    m.insert(
        "channel_mask".into(),
        blob.floats(&channels, vec![64], false)?,
    );
    let embeddings: &[u8; 16 * 256 * 4] = include_bytes!("time_embeddings.f32le");
    for (i, bytes) in embeddings.chunks_exact(256 * 4).enumerate() {
        m.insert(format!("time_{i}"), blob.store(bytes, vec![1, 256], "F32")?);
    }
    Ok(())
}
fn shared_noise(path: &Path, out: &Path) -> Result<()> {
    let mut f = File::open(path)?;
    let (h, start) = header(&mut f)?;
    let mut read = |name: &str, shape: &[usize]| -> Result<Vec<u8>> {
        let t = h.get(name).context("missing noise tensor")?;
        ensure!(t.shape == shape && t.dtype == "BF16");
        let mut bytes = vec![0; shape.iter().product::<usize>() * 2];
        ensure!(t.data_offsets[1].checked_sub(t.data_offsets[0]) == Some(bytes.len() as u64));
        f.seek(SeekFrom::Start(start + t.data_offsets[0]))?;
        f.read_exact(&mut bytes)?;
        Ok(bytes)
    };
    let a = read("action", &[1, 33, 64])?;
    fs::write(out.join("seed42-action-tail.bf16"), &a[128..])?;
    let video = read("video", &[1, 48, 9, 12, 19])?;
    let mut tail = Vec::with_capacity(480 * 192 * 2);
    for t in 1..9 {
        for py in 0..6 {
            for px in 0..10 {
                for dy in 0..2 {
                    for dx in 0..2 {
                        for c in 0..48 {
                            let x = px * 2 + dx;
                            if x == 19 {
                                tail.extend([0, 0]);
                            } else {
                                let off = (((c * 9 + t) * 12 + py * 2 + dy) * 19 + x) * 2;
                                tail.extend_from_slice(&video[off..off + 2]);
                            }
                        }
                    }
                }
            }
        }
    }
    fs::write(out.join("seed42-video-tail.bf16"), tail)?;
    Ok(())
}
pub fn prepare(model: &Path, out: &Path, nodes: &[Node], noise: Option<&Path>) -> Result<Manifest> {
    let cfg = json_file(&model.join("transformer/config.json"))?;
    for (name, value) in [
        ("num_hidden_layers", 28),
        ("hidden_size", 2048),
        ("num_attention_heads", 16),
        ("num_key_value_heads", 8),
        ("action_dim", 64),
        ("latent_channel", 48),
        ("num_embodiment_domains", 34),
        ("intermediate_size", 9216),
    ] {
        ensure!(cfg[name] == value, "unsupported {name}");
    }
    let contract = json_file(&model.join("axol-action-contract.json"))?;
    ensure!(
        contract["domain_id"] == 33
            && contract["raw_action_dim"] == 20
            && contract["action_chunk_size"] == 32
            && contract["representation"] == "axol_cartesian_tools_v1",
        "unsupported Cartesian contract"
    );
    let path = out.canonicalize()?.join("constants.bin");
    let mut blob = Constants {
        file: File::create(&path)?,
        path,
    };
    let needed = nodes
        .iter()
        .filter(|n| n.kind == "load")
        .map(|n| n.value.as_str().unwrap().to_owned())
        .collect();
    let mut m = Manifest::new();
    add_weights(model, &needed, &mut blob, &mut m)?;
    add_constants(model, &mut blob, &mut m)?;
    for name in needed {
        if !m.contains_key(&name) {
            bail!("missing checkpoint weight {name}");
        }
    }
    if let Some(path) = noise {
        shared_noise(path, out)?;
    }
    Ok(m)
}
