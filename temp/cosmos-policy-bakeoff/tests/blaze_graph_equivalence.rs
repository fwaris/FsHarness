//! Archive-dependent audit of the complete, ordered execution plan and every tensor byte.
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    env,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Deserialize)]
struct Source {
    file: PathBuf,
    offset: u64,
    size: usize,
    shape: Vec<usize>,
    dtype: String,
}

fn json<T: serde::de::DeserializeOwned>(dir: &Path, name: &str) -> Result<T> {
    Ok(serde_json::from_reader(File::open(dir.join(name))?)?)
}
fn compare_tensors(name: &str, a: &Source, b: &Source) -> Result<()> {
    ensure!(
        a.shape == b.shape && a.dtype == b.dtype && a.size == b.size,
        "{name}: tensor layout"
    );
    let mut fa = File::open(&a.file)?;
    let mut fb = File::open(&b.file)?;
    fa.seek(SeekFrom::Start(a.offset))?;
    fb.seek(SeekFrom::Start(b.offset))?;
    let mut left = vec![0; 65536];
    let mut right = vec![0; 65536];
    let mut remaining = a.size;
    while remaining > 0 {
        let n = remaining.min(left.len());
        fa.read_exact(&mut left[..n])?;
        fb.read_exact(&mut right[..n])?;
        ensure!(left[..n] == right[..n], "{name}: tensor bytes");
        remaining -= n;
    }
    Ok(())
}

#[test]
#[ignore = "requires the deployed Cartesian checkpoint and archived reference graph"]
fn complete_blaze_graph_matches_archive() -> Result<()> {
    let capture = Path::new(env!("CARGO_MANIFEST_DIR")).join("results/capture");
    let reference = capture.join("blaze-policy-fast");
    let output = PathBuf::from(
        env::var_os("BLAZE_GRAPH_TEST_OUTPUT")
            .context("set BLAZE_GRAPH_TEST_OUTPUT to a new directory")?,
    );
    let model =
        env::var_os("BLAZE_MODEL").context("set BLAZE_MODEL to the merged model directory")?;
    ensure!(
        Command::new(env!("CARGO_BIN_EXE_build_blaze_graph"))
            .arg(model)
            .arg(&output)
            .arg(capture.join("initial.safetensors"))
            .status()?
            .success(),
        "graph build failed"
    );
    for name in ["graph.json", "probes.json"] {
        ensure!(
            json::<Value>(&reference, name)? == json::<Value>(&output, name)?,
            "{name} differs"
        );
    }
    for name in ["seed42-action-tail.bf16", "seed42-video-tail.bf16"] {
        ensure!(
            fs::read(reference.join(name))? == fs::read(output.join(name))?,
            "{name} differs"
        );
    }
    let a: BTreeMap<String, Source> = json(&reference, "manifest.json")?;
    let b: BTreeMap<String, Source> = json(&output, "manifest.json")?;
    ensure!(a.keys().eq(b.keys()), "tensor names differ");
    for (name, src) in &a {
        compare_tensors(name, src, &b[name])?;
    }
    println!(
        "Verified ordered graph, probes, both replay noise tensors and all {} named tensors",
        a.len()
    );
    Ok(())
}
