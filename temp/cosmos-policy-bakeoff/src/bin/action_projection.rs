//! Compare the first learned action projection using the captured policy input.
use anyhow::{Result, ensure};
use half::bf16;
use safetensors::{Dtype, SafeTensors};
use std::{env, fs, path::Path};

fn read_inputs(path: &Path) -> Result<(Vec<bf16>, Vec<bf16>, Vec<bf16>)> {
    let bytes = fs::read(path)?;
    let tensors = SafeTensors::deserialize(&bytes)?;
    let read = |name: &str, shape: &[usize]| -> Result<Vec<bf16>> {
        let tensor = tensors.tensor(name)?;
        ensure!(
            tensor.dtype() == Dtype::BF16 && tensor.shape() == shape,
            "invalid {name}"
        );
        Ok(tensor
            .data()
            .chunks_exact(2)
            .map(|v| bf16::from_le_bytes([v[0], v[1]]))
            .collect())
    };
    Ok((
        read("action", &[33, 64])?,
        read("weight", &[64, 2048])?,
        read("bias", &[2048])?,
    ))
}

#[cfg(feature = "candle")]
fn candle(x: Vec<bf16>, w: Vec<bf16>, b: Vec<bf16>) -> Result<Vec<bf16>> {
    use candle_core::{Device, Tensor};
    let gpu = Device::new_cuda(0)?;
    let x = Tensor::from_vec(x, (33, 64), &gpu)?;
    let w = Tensor::from_vec(w, (64, 2048), &gpu)?;
    let b = Tensor::from_vec(b, 2048, &gpu)?;
    Ok(x.matmul(&w)?.broadcast_add(&b)?.flatten_all()?.to_vec1()?)
}

#[cfg(feature = "burn")]
fn burn_projection(x: Vec<bf16>, w: Vec<bf16>, b: Vec<bf16>) -> Result<Vec<bf16>> {
    use burn::tensor::{DType, Device, Tensor, TensorData};
    let gpu = Device::cuda(0);
    let upload = |v, shape: [usize; 2]| {
        Tensor::<2>::from_data(TensorData::new(v, shape), (&gpu, DType::BF16))
    };
    let result = upload(x, [33, 64]).matmul(upload(w, [64, 2048])) + upload(b, [1, 2048]);
    Ok(result.into_data().try_to_vec::<bf16>()?)
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().collect();
    ensure!(
        args.len() == 5 && args[1] == "--backend",
        "usage: action_projection --backend candle|burn input.safetensors output.bf16"
    );
    let (x, w, b) = read_inputs(Path::new(&args[3]))?;
    let result: Vec<bf16> = match args[2].as_str() {
        #[cfg(feature = "candle")]
        "candle" => candle(x, w, b)?,
        #[cfg(feature = "burn")]
        "burn" => burn_projection(x, w, b)?,
        _ => anyhow::bail!("requested CUDA backend was not compiled"),
    };
    let bytes: Vec<u8> = result.into_iter().flat_map(bf16::to_le_bytes).collect();
    fs::write(&args[4], bytes)?;
    Ok(())
}
