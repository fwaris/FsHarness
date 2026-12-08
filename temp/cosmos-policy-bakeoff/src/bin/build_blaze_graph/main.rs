//! Compile the fixed Axol Cartesian inference graph directly from a merged checkpoint.
mod model;
mod weights;
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashMap},
    env, fs,
    path::{Path, PathBuf},
};

type Id = usize;
type Names = BTreeMap<String, Id>;
#[derive(Clone, Serialize)]
struct Node {
    kind: String,
    args: Vec<Id>,
    value: Value,
    stage: &'static str,
}

#[derive(Default)]
struct Builder {
    nodes: RefCell<Vec<Node>>,
    ids: RefCell<HashMap<(&'static str, Vec<Id>, Value), Id>>,
    stage: Cell<&'static str>,
}
impl Builder {
    fn op(&self, kind: &'static str, args: &[Id], value: Value) -> Id {
        let key = (kind, args.to_vec(), value.clone());
        let mut ids = self.ids.borrow_mut();
        *ids.entry(key).or_insert_with(|| {
            let mut nodes = self.nodes.borrow_mut();
            let id = nodes.len();
            nodes.push(Node {
                kind: kind.into(),
                args: args.to_vec(),
                value,
                stage: self.stage.get(),
            });
            id
        })
    }
    fn f(&self, k: &'static str, a: &[Id]) -> Id {
        self.op(k, a, Value::Null)
    }
    fn load(&self, s: &str) -> Id {
        self.op("load", &[], json!(s))
    }
    fn input(&self, s: &str) -> Id {
        self.op("input", &[], json!(s))
    }
    fn add(&self, a: Id, b: Id) -> Id {
        self.f("add", &[a, b])
    }
    fn mul(&self, a: Id, b: Id) -> Id {
        self.f("mul", &[a, b])
    }
    fn sub(&self, a: Id, b: Id) -> Id {
        self.add(a, self.f("neg", &[b]))
    }
    fn scale(&self, a: Id, v: f64) -> Id {
        self.op("scale", &[a], json!(v))
    }
    fn cat(&self, a: Id, b: Id, axis: usize) -> Id {
        self.op("cat", &[a, b], json!(axis))
    }
    fn swap(&self, x: Id, a: usize, b: usize) -> Id {
        self.op("swap", &[x], json!([a, b]))
    }
    fn slice(&self, x: Id, a: usize, start: usize, len: usize) -> Id {
        self.op("slice", &[x], json!([a, start, len]))
    }
    fn reshape(&self, x: Id, s: [i32; 4]) -> Id {
        self.op("reshape", &[x], json!(s))
    }
    fn w(&self, name: &str) -> Id {
        self.load(&format!("{name}.weight"))
    }
    fn wt(&self, name: &str) -> Id {
        self.swap(self.w(name), 2, 3)
    }
    fn norm(&self, x: Id, name: &str) -> Id {
        self.f("norm", &[x, self.w(name)])
    }
    fn mm(&self, a: Id, b: Id) -> Id {
        self.f("matmul", &[a, b])
    }
    fn linear(&self, x: Id, name: &str) -> Id {
        self.mm(x, self.wt(name))
    }
}

fn write_json(path: PathBuf, value: &impl Serialize) -> Result<()> {
    use std::io::Write;
    let mut writer = std::io::BufWriter::new(fs::File::create(&path)?);
    serde_json::to_writer(&mut writer, value)?;
    writer.flush()?;
    Ok(())
}

fn build(checkpoint: &Path, out: &Path, noise: Option<&Path>) -> Result<()> {
    let g = Builder::default();
    let mut probes = Names::new();
    let action = model::policy(&g, &mut probes);
    let nodes = g.nodes.into_inner();
    let mut roots: Vec<_> = probes.values().copied().chain([action]).collect();
    roots.sort_unstable();
    roots.dedup();
    let mut remap = HashMap::new();
    let mut ordered = Vec::new();
    for root in roots {
        let mut stack = vec![(root, false)];
        while let Some((id, ready)) = stack.pop() {
            if remap.contains_key(&id) {
                continue;
            }
            if ready {
                let mut node = nodes[id].clone();
                for arg in &mut node.args {
                    *arg = remap[arg];
                }
                remap.insert(id, ordered.len());
                ordered.push(node);
            } else {
                stack.push((id, true));
                stack.extend(nodes[id].args.iter().rev().map(|&a| (a, false)));
            }
        }
    }
    let manifest = weights::prepare(checkpoint, out, &ordered, noise)?;
    for id in probes.values_mut() {
        *id = remap[id];
    }
    write_json(out.join("manifest.json"), &manifest)?;
    write_json(out.join("probes.json"), &probes)?;
    write_json(
        out.join("graph.json.tmp"),
        &json!({"nodes":ordered,"outputs":{"action":remap[&action]}}),
    )?;
    fs::rename(out.join("graph.json.tmp"), out.join("graph.json"))?;
    println!(
        "Built {} nodes from {} tensors",
        ordered.len(),
        manifest.len()
    );
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).map(PathBuf::from).collect();
    ensure!(
        (2..=3).contains(&args.len()),
        "usage: build_blaze_graph MODEL NEW_OUTPUT [INITIAL.safetensors]"
    );
    let out = &args[1];
    let checkpoint = args[0].canonicalize().context("checkpoint directory")?;
    fs::create_dir(out).context("use a new output directory under an existing parent")?;
    if let Err(err) = build(&checkpoint, out, args.get(2).map(PathBuf::as_path)) {
        return Err(err.context("graph build failed; output is incomplete"));
    }
    Ok(())
}
