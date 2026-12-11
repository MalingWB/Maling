use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use camino::{Utf8Path, Utf8PathBuf};
use gold_band::acp::connection::{AdapterConnection, AdapterShutdownReason};
use gold_band::config::{AcpAdapterConfig, catalog_agent_default_config};
use serde_json::{Value, json};

struct Connection(Arc<AdapterConnection>);

impl Drop for Connection {
    fn drop(&mut self) {
        self.0.shutdown(AdapterShutdownReason::StandaloneRelease);
    }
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

#[test]
#[ignore = "requires the installed DeepSeek Harness CLI"]
fn native_session_selects_each_profiles_provider_with_the_same_model_id() {
    let temp = tempfile::tempdir().unwrap();
    let workspace = Utf8PathBuf::from_path_buf(temp.path().join("workspace")).unwrap();
    fs::create_dir(&workspace).unwrap();
    let gateway = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = gateway.local_addr().unwrap();
    let (sent, requests) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for stream in gateway.incoming().take(3) {
            let mut reader = BufReader::new(stream.unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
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
    let mut config = catalog_agent_default_config("deepseek-harness")
        .unwrap()
        .adapter;
    config.env.extend([
        ("DSH_HOME".into(), temp.path().to_str().unwrap().into()),
        ("DSH_TELEMETRY_DISABLED".into(), "1".into()),
        ("MALING_TEST_MODEL_KEY".into(), "local-fixture".into()),
        ("NO_PROXY".into(), "127.0.0.1".into()),
    ]);
    let profiles = temp.path().join("profiles");
    for profile in ["acp", "desktop", "web"] {
        let dir = profiles.join(profile);
        fs::create_dir_all(&dir).unwrap();
        let provider = format!("fixture-{profile}");
        let route = json!({
            "displayName": provider, "api": "openai-completions",
            "baseURL": format!("http://{endpoint}/{provider}/v1"), "apiKeyEnv": "MALING_TEST_MODEL_KEY",
            // A model switch must leave room for DSH's compaction headroom.
            "models": [{"id": "same-model", "name": "Same model", "contextWindow": 131072}]
        });
        let mut definitions = json!({ (provider): route });
        if profile != "acp" {
            definitions["conflicting-route"] = route.clone();
            definitions["fixture-acp"] = route.clone();
        }
        if profile == "web" {
            definitions["bad-header"] = route.clone();
            definitions["bad-header"]["headers"] =
                json!({"Invalid header name": "private-test-value"});
            definitions["missing-key"] = route.clone();
            definitions["missing-key"]["apiKeyEnv"] = json!("MALING_UNSET_DSH_FIXTURE_723");
        }
        let patch = |providers: Value| {
            json!([{"id":"llm-pi-ai","config":{"providers":providers}}]).to_string()
        };
        fs::write(dir.join("cordis.patch.yml"), patch(definitions)).unwrap();
        if profile == "acp" {
            // DSH's home layer replaces the entire provider map. Its route must still
            // be selected even with conflicting declarations in both other profiles.
            fs::write(
                temp.path().join("cordis.patch.yml"),
                patch(json!({"fixture-acp":route})),
            )
            .unwrap();
            fs::write(
                dir.join("cordis.patch.yml"),
                patch(json!({"shadowed-acp":route})),
            )
            .unwrap();
            fs::write(
                dir.join("package.json"),
                json!({"private":true,"dsh":{"profile":{
                    "bundles":["@deepseek-ai/dsh-base","@deepseek-ai/dsh-acp-app"]
                }}})
                .to_string(),
            )
            .unwrap();
        }
    }
    let files = [
        temp.path().join("cordis.patch.yml"),
        profiles.join("acp/cordis.patch.yml"),
        profiles.join("desktop/cordis.patch.yml"),
        profiles.join("web/cordis.patch.yml"),
    ];
    let original = files.each_ref().map(|file| fs::read(file).unwrap());
    let connection = Connection::open(&config, &workspace);
    let session = connection.request("session/new", json!({"cwd":workspace,"mcpServers":[]}));
    let options = session["configOptions"].as_array().unwrap();
    let model = options
        .iter()
        .find(|option| option["category"] == "model")
        .unwrap();
    let groups = model["options"].as_array().unwrap();
    for excluded in [
        "conflicting-route",
        "bad-header",
        "missing-key",
        "shadowed-acp",
    ] {
        assert!(
            groups.iter().all(|group| group["group"] != excluded),
            "{excluded}"
        );
    }
    let warnings = connection.0.model_provider_warnings();
    for (code, provider) in [
        ("dsh.provider-conflict", "conflicting-route"),
        ("dsh.provider-invalid", "bad-header"),
    ] {
        assert!(
            warnings
                .iter()
                .any(|warning| warning.code == code && warning.params["provider"] == provider),
            "{warnings:?}"
        );
    }
    for provider in ["fixture-acp", "fixture-desktop", "fixture-web"] {
        let group = groups
            .iter()
            .find(|group| group["group"] == provider)
            .unwrap_or_else(|| {
                panic!(
                    "missing {provider} in {:?}",
                    groups.iter().map(|g| &g["group"]).collect::<Vec<_>>()
                )
            });
        let value = &group["options"][0]["value"];
        let reply = connection.request(
            "session/set_config_option",
            json!({
                "sessionId": session["sessionId"], "configId": model["id"], "value": value,
            }),
        );
        let selected = reply["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == model["id"])
            .unwrap();
        assert_eq!(&selected["currentValue"], value);
        let reply = connection.request("session/prompt", json!({
            "sessionId": session["sessionId"], "prompt": [{"type": "text", "text": "Reply OK."}],
        }));
        assert_eq!(reply["stopReason"], "end_turn");
        let (request, model) = requests.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(
            request.trim(),
            format!("POST /{provider}/v1/chat/completions HTTP/1.1")
        );
        assert_eq!(model, "same-model");
    }
    connection.request("session/close", json!({"sessionId": session["sessionId"]}));
    drop(connection);
    assert_eq!(
        files.each_ref().map(|file| fs::read(file).unwrap()),
        original
    );
    assert!(!profiles.join("web/package.json").exists());
    assert!(!profiles.join("desktop/package.json").exists());
    fs::remove_file(profiles.join("desktop/cordis.patch.yml")).unwrap();
    fs::write(profiles.join("web/cordis.patch.yml"), "not: [valid").unwrap();
    let reopened = Connection::open(&config, &workspace);
    let session = reopened.request("session/new", json!({"cwd":workspace,"mcpServers":[]}));
    let model = session["configOptions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|option| option["category"] == "model")
        .unwrap();
    let groups = model["options"].as_array().unwrap();
    assert!(groups.iter().any(|group| group["group"] == "fixture-acp"));
    assert!(
        groups
            .iter()
            .all(|group| group["group"] != "fixture-web" && group["group"] != "fixture-desktop")
    );
    assert_eq!(
        reopened.0.model_provider_warnings()[0].code,
        "dsh.profile-unreadable"
    );
    reopened.request("session/close", json!({"sessionId":session["sessionId"]}));
}
