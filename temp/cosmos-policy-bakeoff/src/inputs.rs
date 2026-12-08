use crate::graph::{Input, RequestInputs};
use anyhow::{Context, Result, anyhow, ensure};
use half::bf16;
use rand::SeedableRng;
use rand_chacha::ChaCha12Rng;
use rand_distr::{Distribution, StandardNormal};
use serde_json::Value;
use std::{collections::HashMap, fs, io::Cursor, path::Path};
use tokenizers::Tokenizer;

pub struct Preprocessor {
    tokenizer: Tokenizer,
    shared: Option<(Vec<u8>, Vec<u8>)>,
    pub contract: Value,
}
fn f32_input(values: Vec<f32>, shape: [usize; 4]) -> Input {
    Input {
        bytes: values.into_iter().flat_map(f32::to_le_bytes).collect(),
        shape,
        dtype: "F32",
    }
}
fn bf16_input(values: impl Iterator<Item = f32>, shape: [usize; 4]) -> Input {
    Input {
        bytes: values
            .flat_map(|v| bf16::from_f32(v).to_le_bytes())
            .collect(),
        shape,
        dtype: "BF16",
    }
}
fn rope(pos: &[[f32; 3]]) -> (Input, Input) {
    let mut cos = Vec::with_capacity(pos.len() * 128);
    let mut sin = Vec::with_capacity(cos.capacity());
    for xyz in pos {
        for j in 0..128 {
            let k = j % 64;
            let axis = if k < 60 { k % 3 } else { 0 };
            let f = 1.0 / 100000000f32.powf(k as f32 / 64.0);
            let phase = xyz[axis] * f;
            cos.push(phase.cos());
            sin.push(phase.sin());
        }
    }
    let shape = [1, pos.len(), 1, 128];
    (
        bf16_input(cos.into_iter(), shape),
        bf16_input(sin.into_iter(), shape),
    )
}
fn pixels(png: &[u8]) -> Result<Input> {
    let mut reader = png::Decoder::new(Cursor::new(png)).read_info()?;
    ensure!(
        reader.info().width == 320 && reader.info().height == 192,
        "expected prepared 320x192 RGB image"
    );
    let mut bytes = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut bytes)?;
    ensure!(info.color_type == png::ColorType::Rgb && info.bit_depth == png::BitDepth::Eight);
    let mut values = Vec::with_capacity(320 * 192 * 3);
    for c in 0..3 {
        for dx in 0..2 {
            for dy in 0..2 {
                for h in 0..96 {
                    for w in 0..160 {
                        let idx = ((2 * h + dy) * 320 + 2 * w + dx) * 3 + c;
                        values.push(bytes[idx] as f32 / 127.5 - 1.0);
                    }
                }
            }
        }
    }
    Ok(f32_input(values, [1, 12, 96, 160]))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct RtcPrefix {
    version: u32,
    contract_id: String,
    reference: Vec<[f64; 20]>,
    committed_steps: usize,
    #[serde(default = "default_guidance")]
    max_guidance: f64,
}

fn default_guidance() -> f64 {
    5.0
}

fn rtc_input(value: &Value, contract: &Value) -> Result<Input> {
    let prefix: RtcPrefix =
        serde_json::from_value(value.clone()).context("invalid Cartesian RTC prefix")?;
    ensure!(
        prefix.version == 2
            && contract["contract_id"].as_str() == Some(prefix.contract_id.as_str()),
        "wrong RTC version or contract"
    );
    let count = prefix.reference.len();
    ensure!(
        (2..=32).contains(&count) && (1..count).contains(&prefix.committed_steps),
        "invalid RTC overlap"
    );
    ensure!(
        prefix.max_guidance > 0. && prefix.max_guidance <= 10.,
        "invalid RTC guidance cap"
    );
    // Row zero carries the cap; future rows contain 20 normalized values and one taper weight.
    let mut data = vec![0.; 33 * 21];
    data[0] = prefix.max_guidance as f32;
    let stats = &contract["normalization"]["action"];
    for (i, row) in prefix.reference.iter().enumerate() {
        ensure!(
            row.iter().all(|x| x.abs() <= std::f64::consts::TAU),
            "out-of-range RTC reference"
        );
        for side in [0, 10] {
            ensure!((0.0..=1.0).contains(&row[side + 9]), "invalid RTC gripper");
            let x = &row[side + 3..side + 6];
            let y = &row[side + 6..side + 9];
            let norm = x.iter().map(|v| v * v).sum::<f64>().sqrt();
            ensure!(norm >= 1e-8, "degenerate RTC rotation");
            let dot = (0..3).map(|j| x[j] / norm * y[j]).sum::<f64>();
            ensure!(
                (0..3)
                    .map(|j| (y[j] - dot * (x[j] / norm)).powi(2))
                    .sum::<f64>()
                    .sqrt()
                    >= 1e-8,
                "collinear RTC rotation"
            );
        }
        let base = (i + 1) * 21;
        for (j, val) in row.iter().enumerate() {
            let mean = stats["mean"][j]
                .as_f64()
                .context("RTC normalization mean")?;
            let scale = stats["scale"][j]
                .as_f64()
                .context("RTC normalization scale")?;
            ensure!(scale > 0., "invalid RTC scale");
            data[base + j] = ((val - mean) / scale) as f32;
        }
        let w = (count - i) as f64 / (count - prefix.committed_steps + 1) as f64;
        data[base + 20] = if i < prefix.committed_steps {
            1.
        } else {
            (w * w.exp_m1() / 1f64.exp_m1()) as f32
        };
    }
    Ok(f32_input(data, [1, 1, 33, 21]))
}

impl Preprocessor {
    pub fn new(model: &Path, graph: &Path, replay: bool) -> Result<Self> {
        let tokenizer = Tokenizer::from_file(model.join("text_tokenizer/tokenizer.json"))
            .map_err(|e| anyhow!(e.to_string()))?;
        let contract = serde_json::from_slice(&fs::read(model.join("axol-action-contract.json"))?)?;
        let shared = if replay {
            let a = fs::read(graph.join("seed42-action-tail.bf16"))?;
            let v = fs::read(graph.join("seed42-video-tail.bf16"))?;
            ensure!(a.len() == 32 * 64 * 2 && v.len() == 480 * 192 * 2);
            Some((a, v))
        } else {
            None
        };
        Ok(Self {
            tokenizer,
            shared,
            contract,
        })
    }
    pub fn build(
        &self,
        prompt: &str,
        png: &[u8],
        extra: &Value,
    ) -> Result<(RequestInputs, Vec<f32>)> {
        ensure!(
            extra["axol_contract_id"] == self.contract["contract_id"]
                && extra["axol_geometry_id"] == self.contract["geometry"]["model_id"],
            "wrong policy identity"
        );
        ensure!(
            extra["axol_observation_id"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
                && extra["axol_capture_time_s"]
                    .as_f64()
                    .is_some_and(|t| t > 0.0),
            "missing observation"
        );
        ensure!(
            extra["domain_id"] == 33
                && extra["raw_action_dim"] == 20
                && extra["action_chunk_size"] == 32
                && extra["action_mode"] == "policy"
                && extra["num_inference_steps"] == 16
                && extra["guidance_scale"].as_f64() == Some(1.5)
                && extra["flow_shift"].as_f64() == Some(5.0),
            "unsupported inference settings"
        );
        ensure!(
            extra["image_size"] == serde_json::json!([192, 320, 192, 307])
                && extra["action_start_frame_offset"] == 0
        );
        let state = extra["axol_state"].as_array().context("axol_state")?;
        ensure!(state.len() == 20);
        let normalized = state
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let value = v.as_f64().context("state value")?;
                let stats = &self.contract["normalization"]["state"];
                Ok(((value - stats["mean"][i].as_f64().context("state mean")?)
                    / stats["scale"][i].as_f64().context("state scale")?) as f32)
            })
            .collect::<Result<Vec<_>>>()?;
        let seed = extra["seed"].as_u64().context("unsigned seed")?;
        let mut rng = ChaCha12Rng::seed_from_u64(seed);
        let mut random = || {
            let v: f32 = StandardNormal.sample(&mut rng);
            bf16::from_f32(v).to_le_bytes()
        };
        let (tail, video) = if let Some(noise) = &self.shared {
            ensure!(seed == 42, "shared noise is for seed 42");
            noise.clone()
        } else {
            let mut a = Vec::new();
            for i in 0..32 * 64 {
                a.extend(if i % 64 < 20 { random() } else { [0, 0] });
            }
            let mut v = Vec::new();
            for i in 0..480 * 192 {
                let valid = (i / 192) % 10 != 9 || (i / 48) % 2 == 0;
                v.extend(if valid { random() } else { [0, 0] });
            }
            (a, v)
        };
        let mut action = vec![0u8; 128];
        for (i, v) in normalized.iter().enumerate() {
            action[2 * i..2 * i + 2].copy_from_slice(&bf16::from_f32(*v).to_le_bytes());
        }
        action.extend(tail);
        let mut tensors = HashMap::from([
            ("pixels".into(), pixels(png)?),
            (
                "initial_action".into(),
                Input {
                    bytes: action,
                    shape: [1, 1, 33, 64],
                    dtype: "BF16",
                },
            ),
            (
                "noisy_video_tail".into(),
                Input {
                    bytes: video,
                    shape: [1, 1, 480, 192],
                    dtype: "BF16",
                },
            ),
        ]);
        if let Some(value) = extra.get("axol_rtc") {
            tensors.insert("rtc_prefix".into(), rtc_input(value, &self.contract)?);
        }
        let mut tokens = HashMap::new();
        for (branch, text) in [("conditional", prompt), ("unconditional", "")] {
            let wrapped = format!(
                "\n<|im_start|>system\n<|im_end|>\n<|im_start|>user\n{text}<|im_end|>\n<|im_start|>assistant\n<think>\n"
            );
            let mut ids = self
                .tokenizer
                .encode(wrapped, false)
                .map_err(|e| anyhow!(e.to_string()))?
                .get_ids()
                .to_vec();
            ids.truncate(4096);
            for token in ["<|im_end|>", "<|vision_start|>"] {
                ids.push(self.tokenizer.token_to_id(token).context("special token")?);
            }
            let n = ids.len();
            tokens.insert(branch.into(), ids);
            let positions = (0..n).map(|i| [i as f32; 3]).collect::<Vec<_>>();
            let (c, s) = rope(&positions);
            tensors.insert(format!("{branch}_cos"), c);
            tensors.insert(format!("{branch}_sin"), s);
            let offset = (15000 + n) as f32;
            let mut media = Vec::with_capacity(573);
            for t in 0..9 {
                for h in 0..6 {
                    for w in 0..10 {
                        media.push([offset + t as f32 / 3.75 * 6., h as f32, w as f32]);
                    }
                }
            }
            for t in 0..33 {
                media.push([offset + t as f32 / 15. * 6., 0., 0.]);
            }
            let (c, s) = rope(&media);
            tensors.insert(format!("{branch}_gen_cos"), c);
            tensors.insert(format!("{branch}_gen_sin"), s);
            let mask = (0..n * n)
                .map(|i| if i % n > i / n { -1e30 } else { 0. })
                .collect();
            tensors.insert(
                format!("{branch}_causal_mask"),
                f32_input(mask, [1, 1, n, n]),
            );
        }
        Ok((RequestInputs { tensors, tokens }, normalized))
    }
    pub fn decode(&self, raw: &[f32], condition: &[f32]) -> Result<(Vec<Vec<f32>>, f32)> {
        ensure!(raw.len() == 33 * 64 && raw.iter().all(|x| x.is_finite()));
        let err = raw
            .iter()
            .zip(condition)
            .map(|(a, b)| (a - bf16::from_f32(*b).to_f32()).abs())
            .fold(0.0, f32::max);
        ensure!(err <= 0.01, "conditioned state mismatch {err}");
        let stats = &self.contract["normalization"]["action"];
        let mut decoded = Vec::new();
        for row in raw.chunks_exact(64).skip(1) {
            let mut action = Vec::new();
            for i in 0..20 {
                let scale = bf16::from_f64(stats["scale"][i].as_f64().context("action scale")?);
                let mean = bf16::from_f64(stats["mean"][i].as_f64().context("action mean")?);
                action.push(((bf16::from_f32(row[i]) * scale) + mean).to_f32());
            }
            decoded.push(action);
        }
        Ok((decoded, err))
    }
}
