use super::*;
use serde_json::{Value, json};

fn request(action: &str, item: &str, slug: Option<&str>, payload: Value) -> RuntimeAssetsRequest {
    serde_json::from_str(&json!({"action":action,"asset_type":"skill", "item_id":item,"slug":slug,"payload":payload}).to_string()).unwrap()
}

fn bundle() -> Value {
    json!({"name":"Display Name","description":"summary","content":"---\nname: Display Name\ndescription: summary\n---\nbody", "files":[{"path":"a.txt","content":"abc"},{"path":"b.bin","content_base64":"AP8="}]})
}

#[test]
fn runtime_skill_strict_three_way_dispatch_and_round_trip() {
    let mut inline = bundle();
    inline["asset_key"] = json!("my-key");
    inline["conflict_strategy"] = json!("overwrite");
    assert!(
        matches!(classify(request("install", "", Some("wrong"), inline.clone())), Ok(Order::Install{ key, overwrite:true, .. }) if key == "my-key")
    );
    inline.as_object_mut().unwrap().remove("conflict_strategy");
    let Order::Install {
        key,
        bundle,
        overwrite,
    } = classify(request(
        "install",
        "market-item",
        Some("outer-slug"),
        inline,
    ))
    .unwrap()
    else {
        panic!("expected market install")
    };
    assert_eq!(key, "outer-slug");
    assert!(!overwrite);
    assert_eq!(bundle.files[1].bytes, [0, 255]);
    let output = serde_json::to_value(WireSkillBundle::export(bundle).unwrap()).unwrap();
    assert_eq!(output, self::bundle());
    for action in ["install", "export"] {
        assert!(
            matches!(classify(request(action,"",None,json!({"asset_key":"my-key"}))), Ok(Order::Export(key)) if key=="my-key")
        );
    }
    assert!(
        matches!(classify(request("uninstall","",None,json!({"asset_key":"my-key"}))), Ok(Order::Uninstall(key)) if key=="my-key")
    );
}

#[test]
fn runtime_skill_partial_payload_never_falls_through_to_export_or_install() {
    for payload in [
        json!({}),
        json!({"asset_key":" "}),
        json!({"asset_key":"k","name":"n"}),
        json!({"asset_key":"k","content":null}),
        json!({"asset_key":"k","files":[]}),
        json!({"asset_key":"k","provider":"x"}),
        json!({"asset_key":"k","conflict_strategy":"skip"}),
        bundle(),
    ] {
        assert!(classify(request("install", "", Some("not-inline-key"), payload)).is_err());
    }
    assert!(classify(request("install", "id", None, bundle())).is_err());
    assert!(
        classify(request(
            "install",
            "id",
            Some("k"),
            json!({"asset_key":"not-a-body"})
        ))
        .is_err()
    );
    for (field, value) in [
        ("files", json!(null)),
        ("conflict_strategy", json!("merge")),
        ("description", json!(null)),
        ("name", json!("")),
    ] {
        let mut bad = bundle();
        bad[field] = value;
        assert!(classify(request("install", "id", Some("k"), bad)).is_err());
    }
    assert!(classify(request("export", "id", Some("k"), bundle())).is_err());
    assert!(
        classify(request(
            "uninstall",
            "",
            None,
            json!({"asset_key":"k","content":"body"})
        ))
        .is_err()
    );
}

#[test]
fn runtime_skill_rejects_invalid_file_encoding_and_counts_root_file() {
    for attachment in [
        json!({"path":"p"}),
        json!({"path":"p","content":null}),
        json!({"path":"p","content":"x","content_base64":"eA=="}),
        json!({"path":"p","content":"x","content_base64":null}),
        json!({"path":"p","content_base64":"----"}),
    ] {
        let mut body = bundle();
        body["files"] = json!([attachment]);
        assert!(classify(request("install", "id", Some("k"), body)).is_err());
    }
    let mut body = bundle();
    body["files"] = json!(vec![
        json!({"path":"a","content":""});
        RUNTIME_SKILL_MAX_FILES - 1
    ]);
    assert!(classify(request("install", "id", Some("k"), body.clone())).is_ok());
    body["files"]
        .as_array_mut()
        .unwrap()
        .push(json!({"path":"extra","content":""}));
    assert!(classify(request("install", "id", Some("k"), body)).is_err());
}

#[test]
fn runtime_skill_decoded_byte_limits_precede_write_and_reject_oversized_base64() {
    let mut body: WireSkillBundle = serde_json::from_value(bundle()).unwrap();
    body.content = "x".repeat(RUNTIME_SKILL_MAX_FILE_BYTES);
    body.files = vec![WireSkillFile {
        path: "ok".into(),
        content: None,
        content_base64: Some(STANDARD.encode(vec![0xff; RUNTIME_SKILL_MAX_FILE_BYTES])),
    }];
    assert!(body.into_bundle().is_ok());
    let mut body: WireSkillBundle = serde_json::from_value(bundle()).unwrap();
    body.content = "x".repeat(RUNTIME_SKILL_MAX_FILE_BYTES);
    body.files[0].content = Some("y".repeat(RUNTIME_SKILL_MAX_FILE_BYTES));
    assert!(body.into_bundle().is_err()); // last binary exceeds the aggregate budget
    let mut body: WireSkillBundle = serde_json::from_value(bundle()).unwrap();
    body.files[1].content_base64 =
        Some("!".repeat(RUNTIME_SKILL_MAX_FILE_BYTES.div_ceil(3) * 4 + 1));
    assert!(
        body.into_bundle()
            .unwrap_err()
            .to_string()
            .contains("base64 exceeds limit")
    );
    let mut body: WireSkillBundle = serde_json::from_value(bundle()).unwrap();
    body.content = "x".repeat(RUNTIME_SKILL_MAX_FILE_BYTES + 1);
    assert!(body.into_bundle().is_err());
}

#[test]
fn runtime_skill_skipped_install_does_not_publish_a_change_or_invent_a_local_name() {
    let (result, event) = install_result("my-key".into(), "Incoming name", false);
    assert!(event.is_none());
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({"installed_key":"my-key", "outcome":"reused-existing"})
    );
    let (result, event) = install_result("my-key".into(), "Actual name", true);
    assert!(matches!(event, Some(Change::Installed(name)) if name == "Actual name"));
    assert_eq!(
        serde_json::to_value(result).unwrap(),
        json!({"installed_key":"my-key", "installed_display_name":"Actual name"})
    );
}

#[test]
fn runtime_skill_list_only_explicit_and_legacy_limits_are_independent() {
    let scope = super::super::list_scope("skill");
    assert!(scope.supported && scope.want_skill && !scope.want_role && !scope.want_workflow);
    for other in ["all", "", "role", "workflow", "future"] {
        assert!(!super::super::list_scope(other).want_skill);
    }
    let mut body: WireSkillBundle = serde_json::from_value(bundle()).unwrap();
    body.files[0].content =
        Some("x".repeat(gold_band::skill::SKILL_BUNDLE_MAX_FILE_BYTES as usize + 1));
    assert!(body.into_bundle().is_ok());
}

#[tokio::test]
async fn runtime_skill_late_detail_uses_reserved_report_budget_and_stops_waiting_at_deadline() {
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client =
        MulticaClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let app = tauri::test::mock_app();
    let start = Instant::now();
    let lease = RuntimeAssetLease {
        work_until: start + Duration::from_millis(500),
        report_until: start + Duration::from_secs(2),
    };
    // Deliver the headers but not the body. The second connection must be the failure report,
    // not a detail retry. Keep its response open too: the handler must abandon that wait.
    let mock = async {
        let (detail, _) = listener.accept().await.unwrap();
        let mut detail = BufReader::new(detail);
        let mut line = String::new();
        detail.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("GET /api/daemon/runtimes/r/assets/request/late "));
        detail
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\n{")
            .await
            .unwrap();
        let (report, _) = listener.accept().await.unwrap();
        let mut report = BufReader::new(report);
        line.clear();
        report.read_line(&mut line).await.unwrap();
        assert!(line.starts_with("POST /api/daemon/runtimes/r/assets/install/late/result "));
        let mut len = None;
        loop {
            line.clear();
            assert!(report.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                len = Some(value.trim().parse::<usize>().unwrap());
            }
        }
        let mut bytes = vec![0; len.unwrap()];
        report.read_exact(&mut bytes).await.unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["status"], "failed");
        assert_eq!(body["error"], WORK_EXPIRED);
        // Return the live sockets; keep both responses incomplete until processing ends.
        (detail, report)
    };
    let process = super::super::process_claimed_asset(
        app.handle(),
        &client,
        "r",
        "late".into(),
        "install",
        lease,
    );
    let (drain, _connections) = tokio::time::timeout(Duration::from_secs(5), async {
        tokio::join!(process, mock)
    })
    .await
    .expect("report wait exceeded lease");
    assert!(drain && Instant::now() >= lease.report_until);
    let mut polled = false;
    lease.report("late", async { polled = true }).await;
    assert!(
        !polled,
        "no new attempt may start after the reporting deadline"
    );
}

#[tokio::test]
async fn runtime_skill_non_running_detail_never_writes_or_overwrites_terminal_result() {
    use std::time::{Duration, Instant};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let client =
        MulticaClient::new(format!("http://{}", listener.local_addr().unwrap()), None).unwrap();
    let app = tauri::test::mock_app(); // no managed home: a mis-dispatch would send a failure
    for status in ["completed", "failed", "expired", "pending"] {
        let mut detail = request("uninstall", "", None, json!({"asset_key":"test-only"}));
        detail.status = Some(status.into());
        let until = Instant::now() + Duration::from_millis(150);
        super::super::fulfill_runtime_assets_request(
            app.handle(),
            &client,
            "r",
            "terminal".into(),
            detail,
            RuntimeAssetLease {
                work_until: until,
                report_until: until,
            },
        )
        .await;
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock,
            "{status}"
        );
    }
}

#[test]
fn runtime_skill_expired_mutation_is_refused_before_accessing_the_library() {
    let manager = SkillManager::new(
        gold_band::storage::GoldBandPaths::new("test-only"),
        Default::default(),
    );
    let err = execute(
        &manager,
        Order::Uninstall(String::new()),
        std::time::Instant::now(),
    )
    .err()
    .unwrap();
    assert_eq!(err.to_string(), WORK_EXPIRED);
}

#[test]
fn runtime_skill_mutation_wait_queued_deadline_fails_without_ever_starting() {
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    let (mutated, observed) = mpsc::channel();
    runtime.block_on(async {
        // Occupy the only worker until AFTER the result is due. This creates genuine queue
        // contention, independent of scheduling order or the speed of simulated file I/O.
        let (occupied, ready) = tokio::sync::oneshot::channel();
        let (release, held) = mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || { occupied.send(()).unwrap(); let _ = held.recv(); });
        ready.await.unwrap();
        let until = Instant::now() + Duration::from_millis(50);
        let result = tokio::time::timeout(Duration::from_secs(1), run_mutation_before(until, move || { mutated.send(()).unwrap(); Ok(()) })).await;
        drop(release);
        blocker.await.unwrap();
        assert_eq!(result.expect("queued mutation kept waiting for the occupied worker; no failure available to report").unwrap_err().to_string(), WORK_EXPIRED);
    });
    drop(runtime); // all blocking jobs that could resume have now finished
    assert_eq!(observed.try_recv(), Err(mpsc::TryRecvError::Disconnected));
}

#[tokio::test]
async fn runtime_skill_mutation_wait_started_transaction_returns_real_result_after_deadline() {
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, held) = mpsc::channel::<()>();
    let until = Instant::now() + Duration::from_millis(500);
    let mut result = tokio::spawn(run_mutation_before(until, move || {
        started.send(()).unwrap();
        held.recv().unwrap();
        Ok("committed")
    }));
    ready.await.unwrap();
    assert!(
        tokio::time::timeout_at((until + Duration::from_millis(30)).into(), &mut result)
            .await
            .is_err(),
        "must not report failure for a started transaction"
    );
    release.send(()).unwrap();
    assert_eq!(result.await.unwrap().unwrap(), "committed");
}
