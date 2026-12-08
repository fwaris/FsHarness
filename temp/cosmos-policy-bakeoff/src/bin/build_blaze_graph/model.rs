use super::*;

// Effective schedule captured from the deployed 16-step, shift-5 UniPC request.
// The checkpoint scheduler defaults differ from the deployed action route.
#[derive(serde::Deserialize)]
struct Step {
    sigma: f64,
    ratio: f64,
    advance: f64,
    predictor: f64,
    corrector: [f64; 3],
}
const DEPTH: usize = 28;

fn vision(g: &Builder) -> Id {
    let conv = |x, n: &str, stride, pad, right| {
        g.op(
            "conv",
            &[
                x,
                g.w(&format!("vae.{n}")),
                g.load(&format!("vae.{n}.bias")),
            ],
            json!([stride, pad, right]),
        )
    };
    let norm = |x, n: &str| g.f("wan_norm", &[x, g.load(&format!("vae.{n}.gamma"))]);
    let resnet = |x, n: &str, shortcut| {
        let residual = if shortcut {
            conv(x, &format!("{n}.conv_shortcut"), 1, 0, 0)
        } else {
            x
        };
        let mut y = x;
        for i in 1..=2 {
            y = conv(
                g.f("silu", &[norm(y, &format!("{n}.norm{i}"))]),
                &format!("{n}.conv{i}"),
                1,
                1,
                0,
            );
        }
        g.add(residual, y)
    };
    let mut x = conv(
        g.f("bf16", &[g.input("pixels")]),
        "encoder.conv_in",
        1,
        1,
        0,
    );
    for (i, ch) in [160, 320, 640, 640].into_iter().enumerate() {
        let key = format!("encoder.down_blocks.{i}");
        let res = g.op(
            "short_pool",
            &[x],
            json!([
                if i < 3 { 2 } else { 1 },
                if i == 1 || i == 2 { 2 } else { 1 },
                ch
            ]),
        );
        for j in 0..2 {
            x = resnet(
                x,
                &format!("{key}.resnets.{j}"),
                j == 0 && (i == 1 || i == 2),
            );
        }
        if i < 3 {
            x = conv(x, &format!("{key}.downsampler.resample.1"), 2, 0, 1);
        }
        x = g.add(x, res);
    }
    x = resnet(x, "encoder.mid_block.resnets.0", false);
    let att = "encoder.mid_block.attentions.0";
    let qkv = conv(
        norm(x, &format!("{att}.norm")),
        &format!("{att}.to_qkv"),
        1,
        0,
        0,
    );
    let qkv = g.swap(g.reshape(qkv, [1, 1, 1920, 240]), 2, 3);
    let y = g.f(
        "vae_attention",
        &[
            g.slice(qkv, 3, 0, 640),
            g.slice(qkv, 3, 640, 640),
            g.slice(qkv, 3, 1280, 640),
        ],
    );
    x = g.add(
        x,
        conv(
            g.reshape(g.swap(y, 2, 3), [1, 640, 12, 20]),
            &format!("{att}.proj"),
            1,
            0,
            0,
        ),
    );
    x = resnet(x, "encoder.mid_block.resnets.1", false);
    x = conv(
        g.f("silu", &[norm(x, "encoder.norm_out")]),
        "encoder.conv_out",
        1,
        1,
        0,
    );
    x = g.slice(conv(x, "quant_conv", 1, 0, 0), 1, 0, 48);
    let mean = g.f("bf16", &[g.load("vae.latents_mean")]);
    let std = g.f("bf16", &[g.load("vae.latents_std")]);
    g.slice(g.f("div", &[g.sub(x, mean), std]), 3, 0, 19)
}

struct ContextKv {
    layers: Vec<[Id; 2]>,
    cos: Id,
    sin: Id,
}
fn text_context(g: &Builder, branch: &str, probes: &mut Names) -> ContextKv {
    let mut x = g.op("embedding", &[g.w("embed_tokens")], json!(branch));
    let input = |name: &str| g.input(&format!("{branch}_{name}"));
    let (cos, sin, mask) = (input("cos"), input("sin"), input("causal_mask"));
    let rotate = |x| {
        let rotated = g.cat(
            g.f("neg", &[g.slice(x, 3, 64, 64)]),
            g.slice(x, 3, 0, 64),
            3,
        );
        g.add(g.mul(x, cos), g.mul(rotated, sin))
    };
    let grouped = |x| g.swap(g.reshape(g.cat(x, x, 3), [1, -1, 16, 128]), 1, 2);
    let mut layers = Vec::new();
    for i in 0..DEPTH {
        let key = format!("layers.{i}");
        let name = format!("{key}.self_attn");
        let y = g.norm(x, &format!("{key}.input_layernorm"));
        let project = |n: &str, h| g.reshape(g.linear(y, &format!("{name}.{n}")), [1, -1, h, 128]);
        let k = project("to_k", 8);
        let v = project("to_v", 8);
        let gen_k = rotate(g.norm(k, &format!("{name}.k_norm_und_for_gen")));
        layers.push([gen_k, v]);
        if i == 0 || i + 1 == DEPTH {
            for (j, id) in [gen_k, v].into_iter().enumerate() {
                probes.insert(format!("{branch}_context.0.{i}.{j}"), id);
            }
        }
        if i + 1 == DEPTH {
            break;
        }
        let q = g.swap(rotate(project("to_q", 16)), 1, 2);
        let z = g.f(
            "causal_attention",
            &[q, grouped(rotate(k)), grouped(v), mask],
        );
        x = g.add(
            x,
            g.linear(
                g.reshape(g.swap(z, 1, 2), [1, 1, -1, 2048]),
                &format!("{name}.to_out"),
            ),
        );
        let z = g.f(
            "relu",
            &[g.linear(
                g.norm(x, &format!("{key}.post_attention_layernorm")),
                &format!("{key}.mlp.up_proj"),
            )],
        );
        x = g.add(x, g.linear(g.mul(z, z), &format!("{key}.mlp.down_proj")));
    }
    let (cos, sin) = (input("gen_cos"), input("gen_sin"));
    probes.insert(format!("{branch}_context.1.0"), cos);
    probes.insert(format!("{branch}_context.1.1"), sin);
    ContextKv { layers, cos, sin }
}

fn denoise(g: &Builder, step: usize, state: [Id; 2], ctx: &[ContextKv; 2]) -> [[Id; 2]; 2] {
    let time_linear = |x, n: &str| {
        g.add(
            g.mm(x, g.swap(g.f("float", &[g.w(n)]), 2, 3)),
            g.f("float", &[g.load(&format!("{n}.bias"))]),
        )
    };
    let domain = |x, n: &str| g.add(g.mm(x, g.w(&format!("{n}.fc"))), g.w(&format!("{n}.bias")));
    let linear = |x, n: &str| g.add(g.linear(x, n), g.load(&format!("{n}.bias")));
    let t = time_linear(g.load(&format!("time_{step}")), "time_embedder.linear_1");
    let t = g.f(
        "bf16",
        &[time_linear(g.f("silu", &[t]), "time_embedder.linear_2")],
    );
    let video = g.add(
        linear(state[1], "proj_in"),
        g.mul(t, g.load("video_mask_tokens")),
    );
    let action = g.add(
        domain(state[0], "action_proj_in"),
        g.load("action_modality_embed"),
    );
    let action = g.add(action, g.mul(t, g.load("action_mask")));
    let h = g.cat(video, action, 2);
    let mut h = g.cat(h, h, 2);
    let packed = |x| g.f("packed_weight", &[x]);
    for i in 0..DEPTH {
        let layer = format!("layers.{i}");
        let att = format!("{layer}.self_attn");
        let weight = |s: &str| g.wt(&format!("{att}.{s}"));
        let qkv = packed(g.cat(
            g.cat(weight("add_q_proj"), weight("add_k_proj"), 3),
            weight("add_v_proj"),
            3,
        ));
        let hnorm = g.f(
            "norm_mma_a",
            &[h, g.w(&format!("{layer}.input_layernorm_moe_gen"))],
        );
        let qkv = g.mm(hnorm, qkv);
        let rope = g.f(
            "dual_rope",
            &[
                qkv,
                g.w(&format!("{att}.norm_added_q")),
                g.w(&format!("{att}.norm_added_k")),
                ctx[0].cos,
                ctx[0].sin,
                ctx[1].cos,
                ctx[1].sin,
            ],
        );
        let attended = g.f(
            "dual_gqa",
            &[
                rope,
                ctx[0].layers[i][0],
                ctx[0].layers[i][1],
                ctx[1].layers[i][0],
                ctx[1].layers[i][1],
            ],
        );
        let res = g.f(
            "linear_residual",
            &[attended, packed(weight("to_add_out")), h],
        );
        let post = g.f(
            "norm_mma_a",
            &[
                res,
                g.w(&format!("{layer}.post_attention_layernorm_moe_gen")),
            ],
        );
        h = g.f(
            "fused_mlp",
            &[
                post,
                packed(g.wt(&format!("{layer}.mlp_moe_gen.up_proj"))),
                packed(g.wt(&format!("{layer}.mlp_moe_gen.down_proj"))),
                res,
            ],
        );
    }
    [0, 1].map(|b| {
        let y = g.norm(g.slice(h, 2, b * 573, 573), "norm_moe_gen");
        [
            domain(g.slice(y, 2, 540, 33), "action_proj_out"),
            linear(g.slice(y, 2, 0, 540), "proj_out"),
        ]
    })
}

pub fn policy(g: &Builder, probes: &mut Names) -> Id {
    g.stage.set("encoding");
    let image = vision(g);
    probes.insert("observed-image".into(), image);
    let video = g.cat(g.f("patch_image", &[image]), g.input("noisy_video_tail"), 2);
    let initial = [g.input("initial_action"), video];
    let ctx = ["conditional", "unconditional"].map(|b| text_context(g, b, probes));
    g.stage.set("sampler");
    let masks = ["action_mask", "video_mask_tokens"].map(|n| g.load(n));
    let clean = ["clean_action", "clean_video"].map(|n| g.f("bf16", &[g.load(n)]));
    let valid = ["channel_mask", "video_valid"].map(|n| g.f("bf16", &[g.load(n)]));
    let mut state = initial;
    let mut previous = initial;
    let mut history = [Vec::new(), Vec::new()];
    let schedule: [Step; 16] = serde_json::from_str(include_str!("unipc_16_shift5.json"))
        .expect("pinned UniPC coefficients");
    let advance = |i: usize, x, m, res| {
        let step = &schedule[i];
        let base = g.sub(g.scale(x, step.ratio), g.scale(m, step.advance));
        match res {
            Some(r) => g.sub(base, g.scale(r, step.advance)),
            None => base,
        }
    };
    for i in 0..16 {
        g.stage.set("denoiser");
        let [cond, uncond] = denoise(g, i, state, &ctx);
        g.stage.set("sampler");
        for k in 0..2 {
            let mut x = state[k];
            let v = g.add(uncond[k], g.scale(g.sub(cond[k], uncond[k]), 1.5));
            let mut v = g.mul(g.mul(v, masks[k]), valid[k]);
            let sigma = schedule[i].sigma;
            if k == 0 {
                v = g.op("rtc_velocity", &[v, x], json!(sigma));
            }
            let m = g.sub(x, g.scale(v, sigma));
            let hist = &mut history[k];
            if i > 0 {
                let delta = g.sub(m, hist[i - 1]);
                let residual = if i == 1 {
                    g.scale(delta, 0.5)
                } else {
                    let [inverse_rk, r0, r1] = schedule[i].corrector;
                    g.add(
                        g.scale(g.scale(g.sub(hist[i - 2], hist[i - 1]), inverse_rk), r0),
                        g.scale(delta, r1),
                    )
                };
                x = advance(i - 1, previous[k], hist[i - 1], Some(residual));
            }
            previous[k] = x;
            let res = if i > 0 && i < 15 {
                Some(g.scale(g.scale(g.sub(hist[i - 1], m), schedule[i].predictor), 0.5))
            } else {
                None
            };
            let updated = advance(i, x, m, res);
            state[k] = g.add(g.mul(updated, masks[k]), g.mul(initial[k], clean[k]));
            hist.push(m);
        }
        probes.insert(format!("step-{i:02}"), state[0]);
    }
    state[0]
}
