# Rust and Blaze Cartesian policy server

This experimental Axol backend builds the Cosmos policy graph from the merged cartesian-1000 checkpoint and serves a 32 × 20 Cartesian trajectory after 16 diffusion steps. The checkpoint, archived observations, and benchmark outputs are external inputs. The graph builder embeds the fixed timestep constants; the Blaze worker compiles the included OpenCL kernels on startup. The tested GPU is an NVIDIA RTX 5090 Laptop GPU.

## Build and serve

From this directory in a Windows Visual Studio x64 developer shell with Rust 1.95.0, the CUDA toolkit and NVIDIA OpenCL driver installed, set the model path to the merged model directory and run:

```powershell
$model = 'D:/s/models/axol-cartesian-experiment/exports/cartesian-1000/model'
$env:LIB = "$env:CUDA_PATH/lib/x64;$env:LIB"
cargo +1.95.0 build --release --locked --features blaze --bin build_blaze_graph --bin policy --bin blaze_replay
New-Item -ItemType Directory -Force results/capture | Out-Null
./target/release/build_blaze_graph.exe $model results/capture/native
./target/release/policy.exe --backend blaze --model $model --graph results/capture/native --port 18111 --noise seeded
```

Use a new graph output directory. The manifest references local files by absolute path, so regenerate it after moving the checkpoint or graph.

## Replay the held-out observations

With the GPU free, run the native replay client from the same directory. It launches its own loopback server. Set the experiment root to the archive containing the checkpoint and evaluation/heldout-1000-v2.

```powershell
$experiment = 'D:/s/models/axol-cartesian-experiment'
./target/release/blaze_replay.exe $experiment results/capture/native results/seeded timing
```

For shared-noise comparisons, supply the archived initial.safetensors as the third graph-builder argument. Replay that graph with mode `parity` for ordinary requests or `rtc` for overlapping action chunks. An optional final path to an earlier Blaze requests.jsonl checks for regressions. Use `blaze_replay compare REFERENCE.jsonl CANDIDATE.jsonl` for Cartesian agreement against an archived vLLM run. Use a fresh results directory for each replay.
