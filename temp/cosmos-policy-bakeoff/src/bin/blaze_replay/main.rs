//! End-to-end offline replay against a fresh loopback Blaze server.
mod cartesian;
use anyhow::{Context, Result, bail, ensure};
use cartesian::{Row, metrics, percentile, relative};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    env,
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[derive(Deserialize)]
struct Case {
    id: String,
    instruction: String,
    image: String,
    image_sha256: String,
    tool_state: Row,
    capture_time_s: f64,
    expected_tools: Vec<Row>,
}
fn read<T: DeserializeOwned>(p: PathBuf) -> Result<T> {
    Ok(serde_json::from_reader(BufReader::new(
        File::open(&p).with_context(|| p.display().to_string())?,
    ))?)
}

// The text encoder sees the serialized JSON, including the evaluator's key order,
// spaces and ASCII escapes. Changing whitespace changes the model input.
fn prompt(instruction: &str) -> Result<String> {
    let caption = format!(
        "Axol dual-arm robot: {} View: overhead stereo left/right above left/right wrist cameras. Actions: left tool position, orientation and gripper, then right tool position, orientation and gripper; poses relative to each observed tool frame.",
        instruction.trim()
    );
    let mut quoted = String::new();
    for ch in serde_json::to_string(&caption)?.chars() {
        if ch < '\u{7f}' {
            quoted.push(ch)
        } else {
            for u in ch.encode_utf16(&mut [0; 2]) {
                quoted.push_str(&format!("\\u{u:04x}"));
            }
        }
    }
    Ok(format!(
        r#"{{"cinematography": {{"framing": "This video contains concatenated views from multiple camera perspectives."}}, "actions": [{{"time": "0:00-0:02", "description": {quoted}, "idle_frame": "0 out of 33."}}], "duration": "2s", "fps": 15.0, "resolution": {{"H": 192, "W": 320}}, "aspect_ratio": "16,9"}}"#
    ))
}

struct Worker(Child);
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
struct Client {
    url: String,
    http: ureq::Agent,
}
impl Client {
    fn get(&self, path: &str) -> Result<Value> {
        Ok(serde_json::from_reader(
            self.http
                .get(&format!("{}{path}", self.url))
                .call()?
                .into_reader(),
        )?)
    }
    fn submit(
        &self,
        model: &str,
        contract: &Value,
        case: &Case,
        picture: &[u8],
        rtc: Option<Value>,
    ) -> Result<Value> {
        let mut extra = json!({"axol_state":case.tool_state,"domain_id":33,"raw_action_dim":20,"action_chunk_size":32,
            "action_mode":"policy","image_size":[192,320,192,307],"action_start_frame_offset":0,
            "use_system_prompt":false,"use_resolution_template":false,"use_duration_template":false,"guardrails":false,
            "num_inference_steps":16,"guidance_scale":1.5,"flow_shift":5.0,"seed":42,"axol_contract_id":contract["contract_id"],
            "axol_geometry_id":contract["geometry"]["model_id"],"axol_observation_id":case.id,"axol_capture_time_s":case.capture_time_s});
        if let Some(prefix) = rtc {
            extra["axol_rtc"] = prefix;
        }
        let prompt = prompt(&case.instruction)?;
        let params = extra.to_string();
        let fields = [
            ("model", model),
            ("prompt", prompt.as_str()),
            ("size", "320x192"),
            ("fps", "15"),
            ("num_frames", "33"),
            ("num_inference_steps", "16"),
            ("guidance_scale", "1.5"),
            ("flow_shift", "5"),
            ("seed", "42"),
            ("extra_params", params.as_str()),
        ];
        let boundary = format!("blaze-{:032x}", rand::random::<u128>());
        let mut body = Vec::new();
        for (key, value) in fields {
            write!(
                body,
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{key}\"\r\n\r\n{value}\r\n"
            )?;
        }
        write!(
            body,
            "--{boundary}\r\nContent-Disposition: form-data; name=\"input_reference\"; filename=\"observation.png\"\r\nContent-Type: image/png\r\n\r\n"
        )?;
        body.extend_from_slice(picture);
        write!(body, "\r\n--{boundary}--\r\n")?;
        let response = self
            .http
            .post(&format!("{}/v1/videos", self.url))
            .set(
                "Content-Type",
                &format!("multipart/form-data; boundary={boundary}"),
            )
            .send_bytes(&body)?;
        let mut job: Value = serde_json::from_reader(response.into_reader())?;
        let id = job["id"].as_str().context("missing job ID")?.to_owned();
        let start = Instant::now();
        while matches!(
            job["status"].as_str(),
            Some("queued" | "running" | "in_progress" | "pending")
        ) {
            ensure!(
                start.elapsed() < Duration::from_secs(120),
                "job {id} timed out"
            );
            thread::sleep(Duration::from_millis(50));
            job = self.get(&format!("/v1/videos/{id}"))?;
        }
        ensure!(
            job["id"] == id && job["status"] == "completed" && job["model"] == model,
            "job {id} failed: {}",
            job["error"]
        );
        Ok(job)
    }
}
fn reference(path: &Path) -> Result<HashMap<String, Value>> {
    let mut result = HashMap::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let row: Value = serde_json::from_str(&line?)?;
        if row["phase"] == "measured" {
            let id = row["case"].as_str().context("archive case")?.to_owned();
            ensure!(result.insert(id, row).is_none(), "duplicate archive case");
        }
    }
    ensure!(result.len() == 16, "incomplete archive");
    Ok(result)
}
fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == "compare") {
        ensure!(
            args.len() == 3,
            "usage: blaze_replay compare REFERENCE.jsonl CANDIDATE.jsonl"
        );
        println!(
            "{}",
            serde_json::to_string_pretty(&cartesian::compare(
                Path::new(&args[1]),
                Path::new(&args[2])
            )?)?
        );
        return Ok(());
    }
    ensure!(
        (4..=5).contains(&args.len()),
        "usage: blaze_replay EXPERIMENT_ROOT GRAPH NEW_OUTPUT parity|rtc|timing [EXPECTED.jsonl]"
    );
    let root = Path::new(&args[0]);
    let graph = Path::new(&args[1]);
    let out = Path::new(&args[2]);
    let mode = args[3].to_str().context("mode")?;
    ensure!(
        matches!(mode, "parity" | "rtc" | "timing"),
        "unknown mode {mode}"
    );
    let archive = args.get(4).map(|p| reference(Path::new(p))).transpose()?;
    let cases_dir = root.join("evaluation/heldout-1000-v2");
    let cases: Vec<Case> = read(cases_dir.join("cases.json"))?;
    ensure!(
        cases.len() == 16 && cases.iter().map(|c| &c.id).collect::<HashSet<_>>().len() == 16,
        "expected 16 unique observations"
    );
    let export = root.join("exports/cartesian-1000");
    let info: Value = read(export.join("export.json"))?;
    let model = info["served_model_name"].as_str().context("model name")?;
    let contract: Value = read(export.join("axol-action-contract.json"))?;
    ensure!(info["contract_id"] == contract["contract_id"]);
    let mut images = Vec::new();
    for c in &cases {
        let image = fs::read(cases_dir.join(&c.image))?;
        ensure!(
            format!("{:x}", Sha256::digest(&image)) == c.image_sha256
                && c.expected_tools.len() == 32,
            "invalid fixture {}",
            c.id
        );
        images.push(image);
    }
    let lock_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("results/gpu.lock");
    fs::create_dir_all(lock_path.parent().unwrap())?;
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    lock.try_lock().context("GPU benchmark slot is busy")?;
    let status = Command::new("docker")
        .args([
            "inspect",
            "axol-cartesian-continuous",
            "--format",
            "{{.State.Running}}",
        ])
        .output()?;
    ensure!(
        status.status.success() && String::from_utf8_lossy(&status.stdout).trim() == "false",
        "exclusive benchmark requires the production container to be off"
    );
    fs::create_dir(out).context("use a fresh output directory")?;
    let port = TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port();
    let client = Client {
        url: format!("http://127.0.0.1:{port}"),
        http: ureq::AgentBuilder::new()
            .redirects(0)
            .timeout(Duration::from_secs(120))
            .build(),
    };
    let binary = env::current_exe()?.with_file_name(format!("policy{}", env::consts::EXE_SUFFIX));
    let noise = if mode == "timing" { "seeded" } else { "shared" };
    let log = File::create(out.join("server.log"))?;
    let startup = Instant::now();
    let mut worker = Worker(
        Command::new(binary)
            .args(["--backend", "blaze", "--model"])
            .arg(export.join("model"))
            .arg("--graph")
            .arg(graph)
            .args(["--port", &port.to_string(), "--noise", noise])
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()?,
    );
    loop {
        if let Some(exit) = worker.0.try_wait()? {
            bail!("policy exited {exit}; see server.log");
        }
        if let Ok(models) = client.get("/v1/models") {
            ensure!(models["data"][0]["id"] == model);
            break;
        }
        ensure!(
            startup.elapsed() < Duration::from_secs(600),
            "policy startup timeout"
        );
        thread::sleep(Duration::from_millis(100));
    }
    let ready = startup.elapsed().as_secs_f64();
    let advertised = client.get("/v1/axol/contract")?;
    ensure!(
        advertised["model"] == model
            && advertised["contract"] == contract
            && advertised["execution"] == "preview_only",
        "contract mismatch"
    );
    let mut results = File::create(out.join("requests.jsonl"))?;
    let mut times = Vec::new();
    let mut phases = vec![];
    if mode == "timing" {
        phases.extend([("first", 1), ("warmup", 16)]);
    }
    phases.push(("measured", 16));
    for (phase, count) in phases {
        for (i, c) in cases.iter().take(count).enumerate() {
            let prefix = if mode == "rtc" {
                let (n, committed) = [(2, 1), (12, 4), (24, 15), (32, 31)][i % 4];
                let rows = c.expected_tools[..n]
                    .iter()
                    .map(|row| relative(&c.tool_state, row))
                    .collect::<Result<Vec<_>>>()?;
                let mut p = json!({"version":2,"contract_id":contract["contract_id"],"reference":rows,"committed_steps":committed});
                if i % 2 == 1 {
                    p["max_guidance"] = json!(2.5);
                }
                Some(p)
            } else {
                None
            };
            let start = Instant::now();
            let job = client.submit(model, &contract, c, &images[i], prefix)?;
            let seconds = start.elapsed().as_secs_f64();
            let p = &job["action"];
            ensure!(
                p["shape"] == json!([1, 32, 20])
                    && p["observation_id"] == c.id
                    && p["contract_id"] == contract["contract_id"]
                    && p["geometry_id"] == contract["geometry"]["model_id"]
                    && p["capture_time_s"] == json!(c.capture_time_s),
                "identity or shape mismatch"
            );
            let err = p["measured_state_max_error"]
                .as_f64()
                .context("missing state error")?;
            ensure!((0.0..=0.01).contains(&err), "state conditioning failed");
            let actions: Vec<Row> = serde_json::from_value(p["data"][0].clone())?;
            let scores = metrics(&c.tool_state, &actions, &c.expected_tools)?;
            let row = json!({"phase":phase,"case":c.id,"model":model,"contract_id":contract["contract_id"],"seconds":seconds,"server_seconds":job["inference_time_s"],
                "actions":actions,"metrics":scores,"state_error":err});
            writeln!(results, "{row}")?;
            if phase == "measured" {
                if let Some(refs) = &archive {
                    let expected = refs.get(&c.id).context("missing archived result")?;
                    for key in ["actions", "model", "contract_id", "state_error"] {
                        ensure!(
                            row[key] == expected[key],
                            "{}: archived {key} mismatch",
                            c.id
                        );
                    }
                    if let Some(metrics) = expected["metrics"].as_object() {
                        for (name, value) in metrics {
                            ensure!(
                                (scores[name].as_f64().context("unknown metric")?
                                    - value.as_f64().context("invalid archived metric")?)
                                .abs()
                                    < 1e-6,
                                "{}: {name} mismatch",
                                c.id
                            );
                        }
                    }
                }
                times.push(seconds);
            }
        }
    }
    let summary = json!({"mode":mode,"noise":noise,"startup_seconds":ready,"measured_requests":times.len(),"exact_archive_match":archive.as_ref().map(|_|true),
        "client_median_seconds":percentile(&times,0.5),"client_p95_seconds":percentile(&times,0.95)});
    fs::write(
        out.join("summary.json"),
        serde_json::to_vec_pretty(&summary)?,
    )?;
    println!("{summary}");
    Ok(())
}
