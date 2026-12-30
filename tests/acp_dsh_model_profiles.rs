use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::net::TcpStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use camino::{Utf8Path, Utf8PathBuf};
use gold_band::acp::client;
use gold_band::acp::connection::{AdapterConnection, AdapterConnectionUse};
use gold_band::config::{AcpAdapterConfig, catalog_agent_default_config};
use serde_json::{Value, json};

struct Connection(AdapterConnectionUse);

fn isolated_config(root: &std::path::Path) -> AcpAdapterConfig {
    let mut config = catalog_agent_default_config("deepseek-harness")
        .unwrap()
        .adapter;
    if let Ok(launcher) = std::env::var("MALING_DSH_BIN") {
        config.command = launcher;
    }
    let user = root.join("user");
    fs::create_dir_all(&user).unwrap();
    for var in [
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        config.env.insert(var.into(), user.to_str().unwrap().into());
    }
    let guard = root.join("loopback.cjs");
    fs::write(
        &guard,
        r#"
const net = require('node:net');
const connect = net.Socket.prototype.connect;
net.Socket.prototype.connect = function(...args) {
  const options = Array.isArray(args[0]) ? args[0][0] : args[0];
  const host = typeof options === 'object' ? options.host : args[1];
  if (!['127.0.0.1', '::1', 'localhost'].includes(host)) throw Error('non-local connection');
  return connect.apply(this, args);
};
for (const key of Object.keys(process.env)) {
  if (/API_KEY|TOKEN|CREDENTIAL|SECRET|PASSWORD/i.test(key)) delete process.env[key];
}
process.env.DEEPSEEK_API_KEY = 'fixture';
const fs = require('node:fs');
const target = process.env.DSH_HOME;
fs.appendFileSync(target + '/boots', JSON.stringify({
  args: process.argv.slice(2), bin: process.argv[1]?.endsWith('bin.js'), node: process.version
}) + '\n');
"#,
    )
    .unwrap();
    config.env.extend([
        (
            "NODE_OPTIONS".into(),
            format!(
                "--require \"{}\"",
                guard.to_string_lossy().replace('\\', "/")
            ),
        ),
        ("AGENTS_HOME".into(), user.to_str().unwrap().into()),
        ("DSH_HOME".into(), root.to_str().unwrap().into()),
        ("DSH_TELEMETRY_DISABLED".into(), "1".into()),
        ("DEEPSEEK_BASE_URL".into(), "http://127.0.0.1:1".into()),
        ("MALING_TEST_MODEL_KEY".into(), "local-fixture".into()),
        ("NO_PROXY".into(), "127.0.0.1".into()),
        ("HTTP_PROXY".into(), "".into()),
        ("HTTPS_PROXY".into(), "".into()),
        ("ALL_PROXY".into(), "".into()),
    ]);
    config
}

impl Connection {
    fn open(config: &AcpAdapterConfig, workspace: &Utf8Path) -> Self {
        let connection = Self(
            AdapterConnection::spawn_standalone(
                "deepseek-harness",
                config,
                workspace,
                false,
                false,
            )
            .unwrap(),
        );
        connection.request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        connection
    }

    fn request(&self, method: &str, params: Value) -> Value {
        let frame = self
            .0
            .begin_request(method, params)
            .unwrap()
            .recv_timeout(Duration::from_secs(120))
            .unwrap_or_else(|error| panic!("{method}: {error}"));
        assert!(frame.get("error").is_none(), "{method}: {}", frame["error"]);
        frame["result"].clone()
    }
}

struct Gateway {
    endpoint: std::net::SocketAddr,
    requests: std::sync::mpsc::Receiver<(String, Value)>,
    finished: Arc<AtomicBool>,
    ledger: Option<std::thread::JoinHandle<()>>,
}

impl Gateway {
    fn stop(&mut self) -> std::thread::Result<()> {
        let Some(ledger) = self.ledger.take() else {
            return Ok(());
        };
        self.finished.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.endpoint);
        ledger.join()
    }

    fn finish(&mut self) {
        self.stop().unwrap();
        assert!(
            self.requests.try_recv().is_err(),
            "unexpected additional HTTP requests"
        );
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        // A failed assertion must not leave a listener in the next test.
        let _ = self.stop();
    }
}

fn listen() -> Gateway {
    let gateway = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = gateway.local_addr().unwrap();
    let (sent, requests) = std::sync::mpsc::channel();
    let finished = Arc::new(AtomicBool::new(false));
    let stopping = finished.clone();
    let ledger = std::thread::spawn(move || {
        for stream in gateway.incoming() {
            let stream = stream.unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let mut reader = BufReader::new(stream);
            let mut request = String::new();
            if reader.read_line(&mut request).unwrap() == 0 && stopping.load(Ordering::Acquire) {
                break;
            }
            let mut length = None;
            for header in reader.by_ref().lines() {
                let header = header.unwrap();
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; length.unwrap()];
            reader.read_exact(&mut body).unwrap();
            let model = serde_json::from_slice::<Value>(&body).unwrap()["model"].clone();
            sent.send((request, model)).unwrap();
            let mut response = String::new();
            for choice in [
                json!({"delta":{"role":"assistant","content":"OK"},"finish_reason":null}),
                json!({"delta":{},"finish_reason":"stop"}),
            ] {
                let chunk = json!({"id":"local", "object":"chat.completion.chunk", "created":1,
                    "model":"same-model", "choices":[{"index":0,"delta":choice["delta"],"finish_reason":choice["finish_reason"]}]});
                response.push_str(&format!("data: {chunk}\n\n"));
            }
            response.push_str("data: [DONE]\n\n");
            write!(reader.get_mut(), "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).unwrap();
        }
    });
    Gateway {
        endpoint,
        requests,
        finished,
        ledger: Some(ledger),
    }
}

fn model_option(config: &Value) -> &Value {
    let models = config["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["category"] == "model")
        .unwrap();
    let groups = models["options"].as_array().unwrap();
    for excluded in ["fixture-desktop", "fixture-web"] {
        assert!(groups.iter().all(|g| g["group"] != excluded), "{excluded}");
    }
    assert!(groups.iter().any(|g| g["group"] == "fixture-acp"));
    models
}

#[test]
#[ignore = "requires the installed DeepSeek Harness CLI"]
fn doctor_and_session_use_the_official_acp_profile() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cwd = Utf8PathBuf::from_path_buf(root.join("workspace")).unwrap();
    fs::create_dir(&cwd).unwrap();
    let mut gateway = listen();
    let config = isolated_config(root);
    let files = ["acp", "desktop", "web"].map(|profile| {
        let dir = root.join("profiles").join(profile);
        fs::create_dir_all(&dir).unwrap();
        if profile == "acp" {
            fs::write(
                dir.join("package.json"),
                json!({"private":true,"dsh":{"profile":{
                    "bundles":["@deepseek-ai/dsh-base","@deepseek-ai/dsh-acp-app"]
                }}})
                .to_string(),
            )
            .unwrap();
        }
        let provider = format!("fixture-{profile}");
        let route = json!({
            "displayName":provider, "api":"openai-completions",
            "baseURL":format!("http://{}/{provider}/v1", gateway.endpoint),
            "apiKeyEnv":"MALING_TEST_MODEL_KEY",
            "models":[{"id":"same-model","name":"Same model","contextWindow":131072}]
        });
        let patch =
            json!([{"id":"llm-pi-ai","config":{"providers":{(provider):route}}}]).to_string();
        let file = dir.join("cordis.patch.yml");
        fs::write(&file, &patch).unwrap();
        (file, patch)
    });

    let id = "deepseek-harness".parse().unwrap();
    let mut agent = catalog_agent_default_config("deepseek-harness").unwrap();
    agent.adapter.env = config.env.clone();
    if std::path::Path::new(&config.command).is_absolute() {
        agent.executable_path = Some(config.command.clone());
    }
    let launch = agent
        .resolve_launch_in(&id, false, false, cwd.as_std_path())
        .unwrap();
    let probe = client::doctor_prepared_with_control(
        &id,
        &launch.adapter,
        cwd.clone(),
        cwd.join("doctor"),
        None,
    )
    .unwrap();
    model_option(&probe.capabilities);

    let connection = Connection::open(&config, &cwd);
    let session = connection.request("session/new", json!({"cwd":cwd,"mcpServers":[]}));
    let model = model_option(&session);
    let group = model["options"]
        .as_array()
        .unwrap()
        .iter()
        .find(|group| group["group"] == "fixture-acp")
        .unwrap();
    let value = &group["options"][0]["value"];
    let reply = connection.request(
        "session/set_config_option",
        json!({
            "sessionId":session["sessionId"], "configId": model["id"], "value":value,
        }),
    );
    assert_eq!(&model_option(&reply)["currentValue"], value);
    let reply = connection.request(
        "session/prompt",
        json!({
            "sessionId": session["sessionId"], "prompt": [{"type": "text", "text": "Reply OK."}],
        }),
    );
    assert_eq!(reply["stopReason"], "end_turn");
    let (request, model) = gateway
        .requests
        .recv_timeout(Duration::from_secs(1))
        .unwrap();
    assert_eq!(
        request.trim(),
        "POST /fixture-acp/v1/chat/completions HTTP/1.1"
    );
    assert_eq!(model, "same-model");
    connection.request("session/close", json!({"sessionId":session["sessionId"]}));
    drop(connection);
    gateway.finish();
    for (file, patch) in files {
        assert_eq!(fs::read_to_string(file).unwrap(), patch);
    }
    let boots = fs::read_to_string(root.join("boots")).unwrap();
    assert_eq!(boots.lines().count(), 2);
    for boot in boots.lines() {
        let boot: Value = serde_json::from_str(boot).unwrap();
        assert_eq!(boot["args"], json!(["--profile", "acp"]));
        assert_eq!(boot["bin"], true);
        eprintln!("DSH official entry with {}", boot["node"]);
    }
}
