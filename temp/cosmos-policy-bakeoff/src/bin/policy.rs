use anyhow::{Context, Result, bail, ensure};
use cosmos_policy_bakeoff::{graph, inputs::Preprocessor};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, VecDeque},
    env,
    io::Read,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

const MODEL: &str = "axol-cartesian-v1-175117af4038-iter-1000";
const LIMIT: usize = 4 * 1024 * 1024;

async fn fields(data: Vec<u8>, content_type: &str) -> Result<HashMap<String, Vec<u8>>> {
    let boundary = multer::parse_boundary(content_type)?;
    let stream = futures_util::stream::once(async move { Ok::<_, std::io::Error>(data) });
    let mut form = multer::Multipart::new(stream, boundary);
    let mut map = HashMap::new();
    while let Some(field) = form.next_field().await? {
        let name = field.name().context("unnamed field")?.to_owned();
        ensure!(
            map.insert(name, field.bytes().await?.to_vec()).is_none(),
            "duplicate field"
        );
    }
    Ok(map)
}

type Form = HashMap<String, Vec<u8>>;
fn read_request(r: &mut Request) -> Result<Form> {
    let content_type = r
        .headers()
        .iter()
        .find(|h| h.field.equiv("Content-Type"))
        .context("content type")?
        .value
        .as_str()
        .to_owned();
    let mut data = Vec::new();
    r.as_reader()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut data)?;
    ensure!(data.len() <= LIMIT, "request too large");
    futures_executor::block_on(fields(data, &content_type))
}
fn predict(
    form: Form,
    engine: &mut dyn graph::Policy,
    prep: &Preprocessor,
    id: &str,
) -> Result<Value> {
    let field = |k: &str| form.get(k).with_context(|| format!("missing {k}"));
    let string = |k: &str| -> Result<&str> { Ok(std::str::from_utf8(field(k)?)?) };
    ensure!(
        string("model")? == MODEL
            && string("size")? == "320x192"
            && string("fps")? == "15"
            && string("num_frames")? == "33"
    );
    let extra: Value = serde_json::from_str(string("extra_params")?)?;
    let start = Instant::now();
    let (request, state) = prep.build(string("prompt")?, field("input_reference")?, &extra)?;
    let raw = engine.infer(&request)?;
    let decode = Instant::now();
    let (action, err) = prep.decode(&raw, &state)?;
    if env::var_os("COSMOS_PROFILE").is_some() {
        eprintln!("DECODE_SECONDS {}", decode.elapsed().as_secs_f64());
    }
    Ok(
        json!({"id":id,"model":MODEL,"object":"video","status":"completed","inference_time_s":start.elapsed().as_secs_f64(),
              "action":{"data":[action],"shape":[1,32,20],"raw_action_dim":20,"domain_id":33,
                        "action_mode":"policy","dtype":"float32","measured_state_max_error":err,
                        "representation":prep.contract["representation"],
                        "contract_id":prep.contract["contract_id"],"observation_id":extra["axol_observation_id"],
                        "geometry_id":extra["axol_geometry_id"],"capture_time_s":extra["axol_capture_time_s"]}}),
    )
}

fn main() -> Result<()> {
    let mut options = HashMap::new();
    let mut args = env::args().skip(1);
    while let Some(key) = args.next() {
        options.insert(key, args.next().context("missing option value")?);
    }
    let backend = options
        .remove("--backend")
        .context("--backend candle|burn|blaze")?;
    let model = PathBuf::from(options.remove("--model").context("--model directory")?);
    let graph_dir = PathBuf::from(options.remove("--graph").context("--graph directory")?);
    let port = options
        .remove("--port")
        .unwrap_or("18111".into())
        .parse::<u16>()?;
    let noise = options.remove("--noise").unwrap_or("seeded".into());
    ensure!(
        ["shared", "seeded"].contains(&noise.as_str()) && options.is_empty(),
        "unsupported options"
    );
    let prep = Preprocessor::new(&model, &graph_dir, noise == "shared")?;
    let contract = prep.contract.clone();
    let jobs = Arc::new(Mutex::new(VecDeque::<(String, Value)>::new()));
    let worker_jobs = Arc::clone(&jobs);
    let (send, recv) = mpsc::sync_channel::<(String, Form)>(1);
    let (ready, init) = mpsc::channel();
    std::thread::spawn(move || {
        let mut engine = match graph::open(&backend, &graph_dir) {
            Ok(e) => e,
            Err(e) => {
                let _ = ready.send(Err(format!("{e:#}")));
                return;
            }
        };
        if ready.send(Ok(())).is_err() {
            return;
        }
        while let Ok((id, input)) = recv.recv() {
            let result = predict(input, &mut *engine, &prep, &id).unwrap_or_else(|e| {
                eprintln!("job {id}: {e:#}");
                json!({"id":id,"model":MODEL,"status":"failed","error":format!("{e:#}")})
            });
            let mut records = worker_jobs.lock().unwrap();
            if let Some((_, slot)) = records.iter_mut().find(|(key, _)| *key == id) {
                *slot = result;
            }
        }
    });
    init.recv()?.map_err(anyhow::Error::msg)?;
    let server = Server::http(("127.0.0.1", port)).map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let json_header = Header::from_bytes("Content-Type", "application/json").unwrap();
    let mut next = 0u64;
    for mut r in server.incoming_requests() {
        let result = match (r.method(), r.url()) {
            (&Method::Get, "/v1/models") => {
                Ok(json!({"object":"list","data":[{"id":MODEL,"object":"model"}]}))
            }
            (&Method::Get, "/v1/axol/contract") => Ok(
                json!({"version":1,"model":MODEL,"contract":contract,"execution":"preview_only"}),
            ),
            (&Method::Post, "/v1/videos") => {
                next += 1;
                let id = format!("bakeoff-{next}");
                read_request(&mut r).and_then(|form| {
                    let queued = json!({"id":id,"model":MODEL,"status":"queued","object":"video"});
                    let mut records = jobs.lock().unwrap();
                    send.try_send((id.clone(), form))
                        .map_err(|_| anyhow::anyhow!("worker unavailable or queue full"))?;
                    if records.len() >= 32 {
                        records.pop_front();
                    }
                    records.push_back((id, queued.clone()));
                    Ok(queued)
                })
            }
            (&Method::Get, path) if path.starts_with("/v1/videos/") => jobs
                .lock()
                .unwrap()
                .iter()
                .find(|(id, _)| Some(id.as_str()) == path.strip_prefix("/v1/videos/"))
                .map(|(_, job)| job.clone())
                .context("unknown job"),
            _ => Err(anyhow::anyhow!("unknown endpoint")),
        };
        let (status, body) = match result {
            Ok(v) => (200, v),
            Err(e) => {
                eprintln!("{e:#}");
                (400, json!({"error":format!("{e:#}")}))
            }
        };
        if let Err(e) = r.respond(
            Response::from_string(body.to_string())
                .with_status_code(StatusCode(status))
                .with_header(json_header.clone()),
        ) {
            eprintln!("response failed: {e}");
        }
    }
    bail!("server stopped")
}
